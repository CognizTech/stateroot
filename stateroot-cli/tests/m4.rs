//! M4 integration tests — stdio MCP server round-trips, federation
//! pull→project flow, instruction block content, install registration.
//! Offline (the stdio server is a child process, no network).

// Each test binary includes this module but uses a subset of its helpers.
#[path = "support/mod.rs"]
mod support;

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::Path;
use std::process::{Command as ProcCommand, Stdio};

use serde_json::{json, Value};
use support::{init_project, stateroot};

/// Spawn the stdio server as a child; returns (stdin, stdout lines, child).
fn mcp_client(config_home: &Path, user_home: &Path, cwd: &Path) -> McpClient {
    mcp_mode(config_home, user_home, cwd, "auto")
}

fn mcp_mode(config_home: &Path, user_home: &Path, cwd: &Path, mode: &str) -> McpClient {
    mcp_native(config_home, user_home, cwd, mode, "")
}

fn mcp_native(
    config_home: &Path,
    user_home: &Path,
    cwd: &Path,
    mode: &str,
    session: &str,
) -> McpClient {
    let bin = assert_cmd::cargo::cargo_bin("stateroot");
    let mut child = ProcCommand::new(bin)
        .arg("mcp-stdio")
        .env("STATEROOT_MCP_MODE", mode)
        .env("CURSOR_CONVERSATION_ID", session)
        .env("ENABLE_TOOL_SEARCH", "false")
        .env("STATEROOT_HOME", config_home)
        .env("STATEROOT_TEST_HOME", user_home)
        .env("STATEROOT_TEST_CMD_PROBES", "")
        .env_remove("DEEPSEEK_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .env_remove("STATEROOT_SYNTHESIS_API_KEY")
        .env_remove("STATEROOT_SYNTHESIS_API_BASE")
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn mcp-stdio");
    let stdin = child.stdin.take().expect("stdin");
    let stdout = BufReader::new(child.stdout.take().expect("stdout"));
    McpClient {
        stdin,
        stdout,
        child,
        next_id: 1,
    }
}

struct McpClient {
    stdin: std::process::ChildStdin,
    stdout: BufReader<std::process::ChildStdout>,
    child: std::process::Child,
    next_id: i64,
}

#[test]
fn native_session_inspection_is_passive_and_rejects_foreign_or_unsupported_receipts() {
    let config = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    init_project(config.path(), home.path(), project.path());
    let archive_id = "a".repeat(64);
    let operation_id = "8b69e8dd-af53-4a38-8efd-087543660781";
    let operations =
        stateroot_core::sessions::codex_native::archive_dir(project.path()).join("operations");
    std::fs::create_dir_all(&operations).unwrap();
    let path = operations.join(format!("{operation_id}.json"));
    let receipt = json!({
        "schema":"stateroot.codex-restore.v1", "operation_id":operation_id,
        "archive_id":archive_id, "source_thread_id":"source", "stage":"prefix_verified",
        "destination_thread_id":"destination", "destination_session_id":null,
        "destination_path":null, "prefix_digest":"prefix", "native_turns_digest":null,
        "effective_config_digest":null, "effective_envelope":null, "observed_continuation":null
    });
    let original = serde_json::to_vec(&receipt).unwrap();
    std::fs::write(&path, &original).unwrap();
    let mut client = mcp_client(config.path(), home.path(), project.path());
    client.call(
        "initialize",
        json!({"clientInfo":{"name":"cursor","version":"1"}}),
    );
    let inspect = |client: &mut McpClient, arguments: Value| {
        client.call(
            "tools/call",
            json!({"name":"native_session_inspect","arguments":arguments}),
        )
    };
    let response = inspect(
        &mut client,
        json!({"archive_id":archive_id,"operation_id":operation_id}),
    );
    let value = McpClient::tool_text(&response);
    assert_eq!(value["native_archive_verified"], false);
    assert_eq!(value["historical_prefix_verified"], false);
    assert!(value["unavailable"].is_string());
    assert!(value["observation"]
        .as_str()
        .unwrap()
        .contains("not reverified"));
    assert_eq!(std::fs::read(&path).unwrap(), original);
    let foreign = inspect(
        &mut client,
        json!({"archive_id":"b".repeat(64),"operation_id":operation_id}),
    );
    assert_eq!(foreign["result"]["isError"], true);
    let missing = inspect(
        &mut client,
        json!({"archive_id":archive_id,"operation_id":"37bde2d0-7186-4bf4-8a92-e44815bac604"}),
    );
    assert_eq!(missing["result"]["isError"], true);
    let mut unsupported = receipt;
    unsupported["schema"] = json!("unsupported");
    std::fs::write(&path, serde_json::to_vec(&unsupported).unwrap()).unwrap();
    let response = inspect(
        &mut client,
        json!({"archive_id":archive_id,"operation_id":operation_id}),
    );
    assert_eq!(response["result"]["isError"], true);
}

impl McpClient {
    fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let request = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        writeln!(self.stdin, "{request}").expect("write request");
        self.stdin.flush().expect("flush");
        let mut line = String::new();
        self.stdout.read_line(&mut line).expect("read reply");
        serde_json::from_str(line.trim()).expect("reply json")
    }

    fn tool_text(reply: &Value) -> Value {
        let text = reply
            .pointer("/result/content/0/text")
            .and_then(|v| v.as_str())
            .expect("tool text");
        serde_json::from_str(text).expect("tool json")
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

#[test]
fn peer_tools_bind_native_delivery_and_restrict_attachment_paths() {
    use stateroot_core::peers::Mailbox;
    let (config, user, workspace) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let (config, user, dir) = (config.path(), user.path(), workspace.path());
    init_project(config, user, dir);
    let mail = Mailbox::open(dir).unwrap();
    let from = mail.join("cursor", "sender").unwrap();
    let target = mail.join("cursor", "reader").unwrap();
    let connect = |session: &str| {
        let mut client = mcp_native(config, user, dir, "full", session);
        client.call(
            "initialize",
            json!({"clientInfo":{"name":"cursor","version":"1"}}),
        );
        client
    };
    let mut sender = connect("sender");
    let mut reader = connect("reader");
    let mut stranger = connect("stranger");
    let invoke = |client: &mut McpClient, name: &str, args: Value| {
        McpClient::tool_text(&client.call("tools/call", json!({"name":name,"arguments":args})))
    };
    let bytes = b"\0\xff\x11\xaf";
    std::fs::write(dir.join("你好.bin"), bytes).unwrap();
    std::fs::write(dir.join(".staterootignore"), "private.bin\n").unwrap();
    std::fs::write(dir.join("private.bin"), bytes).unwrap();
    for bad in [
        "private.bin",
        "../secret",
        ".staterootignore",
        ".git/config",
    ] {
        let result = invoke(
            &mut sender,
            "peer_message",
            json!({"action":"ask","text":"bad","to":target.address,"attach":[bad]}),
        );
        assert!(result["error"].is_string(), "{result}");
    }
    let sent = invoke(
        &mut sender,
        "peer_message",
        json!({"action":"notify","text":"Here is the sample","to":target.address,"attach":["你好.bin"]}),
    );
    let thread = sent["thread"].as_str().unwrap_or_else(|| panic!("{sent}"));
    assert_eq!(sent["from"]["address"], from.address);
    assert_eq!(sent["attachments"][0]["bytes"], 4);
    assert!(!sent.to_string().contains(&dir.display().to_string()));
    std::fs::remove_file(dir.join("你好.bin")).unwrap();
    for client in [&mut sender, &mut stranger] {
        let denied = invoke(
            client,
            "peer_attachment",
            json!({"thread":thread,"out":"new.bin","index":1}),
        );
        assert!(denied["error"].is_string());
    }
    assert!(!dir.join("new.bin").exists());
    let listing = invoke(&mut reader, "peer_attachment", json!({"thread":thread}));
    assert_eq!(listing["attachments"], sent["attachments"]);
    let bad = invoke(
        &mut reader,
        "peer_attachment",
        json!({"thread":thread,"out":"../outside.bin","index":1}),
    );
    assert!(bad["error"].is_string());
    let get = json!({"thread":thread,"out":"new.bin","index":1});
    let saved = invoke(&mut reader, "peer_attachment", get.clone());
    assert_eq!(saved["attachment"]["name"], "你好.bin", "{saved}");
    assert_eq!(std::fs::read(dir.join("new.bin")).unwrap(), bytes);
    assert!(invoke(&mut reader, "peer_attachment", get)["error"].is_string());
    assert!(
        !mail
            .delivery_by_thread(&target, thread)
            .unwrap()
            .unwrap()
            .presented
    );
}

#[test]
fn eager_clients_keep_named_calls_and_reuse_checked_procedures() {
    let config = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let (config, home, project) = (config.path(), home.path(), project.path());
    init_project(config, home, project);
    let mut full = mcp_mode(config, home, project, "full");
    let mut automatic = mcp_client(config, home, project);
    let mut catalogs = Vec::new();
    for client in [&mut full, &mut automatic] {
        client.call(
            "initialize",
            json!({"clientInfo":{"name":"claude-code","version":"1"}}),
        );
        catalogs.push(client.call("tools/list", json!({}))["result"]["tools"].clone());
    }
    let direct = catalogs[1].as_array().unwrap();
    assert_eq!(direct.len(), catalogs[0].as_array().unwrap().len() + 1);
    assert!(direct
        .iter()
        .all(|t| t["_meta"]["anthropic/alwaysLoad"] == true
            && t["description"].as_str().is_some_and(|d| !d.is_empty())));
    for original in catalogs[0].as_array().unwrap() {
        let tool = &original["name"];
        let mut advertised = direct.iter().find(|t| t["name"] == *tool).unwrap().clone();
        assert_eq!(
            advertised["inputSchema"]["properties"]
                .as_object_mut()
                .unwrap()
                .remove("sr_code"),
            Some(json!({"type":"string"}))
        );
        assert_eq!(&advertised, original, "lost definition for {tool}");
        let exact = automatic.call(
            "tools/call",
            json!({"name":"sr_schema","arguments":{"tool":tool}}),
        );
        advertised.as_object_mut().unwrap().remove("_meta");
        assert_eq!(McpClient::tool_text(&exact), advertised);
    }
    let graph = automatic.call("tools/call", json!({"name":"plan_graph","arguments":{}}));
    let count = McpClient::tool_text(&graph)["nodes"]
        .as_array()
        .unwrap()
        .len();
    let reduced = automatic.call(
        "tools/call",
        json!({"name":"plan_graph","arguments":{"sr_code":"data.nodes.len()"}}),
    );
    assert_eq!(McpClient::tool_text(&reduced), count);
    let missing = automatic.call(
        "tools/call",
        json!({"name":"plan_inspect","arguments":{"id":"missing","sr_code":"42"}}),
    );
    assert_eq!(missing["result"]["isError"], true);
    let mut next = mcp_client(config, home, project);
    next.call(
        "initialize",
        json!({"clientInfo":{"name":"cursor","version":"1"}}),
    );
    next.call("tools/list", json!({}));
    let history = next.call("tools/call", json!({"name":"sr_schema","arguments":{}}));
    assert!(McpClient::tool_text(&history)
        .to_string()
        .contains("plan_graph"));
    let script = r#"let a=tool("plan_graph", #{}); let b=tool("handoff_list", #{limit:1}); [a.nodes.len(), b.total, data]"#;
    let result = stateroot(config, home, project)
        .args([
            "--actor", "claude", "mcp", "run", "--save", "brief", "--data", "7",
        ])
        .write_stdin(script)
        .assert()
        .success();
    let a: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    assert_eq!(a[0], count);
    assert_eq!(a[2], 7);
    let reused = stateroot(config, home, project)
        .args([
            "--actor", "cursor", "mcp", "run", "--reuse", "brief", "--data", "8",
        ])
        .assert()
        .success();
    let b: Value = serde_json::from_slice(&reused.get_output().stdout).unwrap();
    assert_eq!(b, json!([count, a[1], 8]));
    for bad in [
        r#"tool("memory_save", #{content:"forbidden"})"#,
        "loop {}",
        "eval(\"1\")",
    ] {
        stateroot(config, home, project)
            .args(["mcp", "run"])
            .write_stdin(bad)
            .assert()
            .failure();
    }
}

#[test]
fn structured_inspection_and_skill_authoring_roundtrip_over_stdio() {
    let config = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    init_project(config.path(), home.path(), project.path());
    std::fs::write(project.path().join("example.txt"), "first").unwrap();
    let snap_context = stateroot_core::snap_context::SnapContext {
        home: home.path().to_path_buf(),
        components: vec![stateroot_core::fidelity::EnvironmentComponent {
            name: "stateroot-cli".into(),
            status: "available".into(),
            observed_version: None,
        }],
        ..Default::default()
    };
    let (root, transition) =
        stateroot_core::roots::create_root(project.path(), "cli", "test", Some(&snap_context))
            .unwrap();
    let mut client = mcp_client(config.path(), home.path(), project.path());
    client.call(
        "initialize",
        json!({"clientInfo":{"name":"cursor","version":"1"}}),
    );
    let list = client.call("tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap();
    for name in [
        "root_inspect",
        "native_session_inspect",
        "root_compare",
        "transition_inspect",
        "handoff_inspect",
        "handoff_list",
        "verification_inspect",
        "plan_inspect",
        "plan_graph",
        "skill_inspect",
        "skill_propose",
    ] {
        assert!(
            tools.iter().any(|tool| tool["name"] == name),
            "missing {name}"
        );
    }
    let call = |client: &mut McpClient, name: &str, args: Value| {
        client.call("tools/call", json!({"name":name,"arguments":args}))
    };
    let root_reply = call(&mut client, "root_inspect", json!({"root":root.id}));
    let value = McpClient::tool_text(&root_reply);
    assert_eq!(value["root"]["id"], root.id);
    assert_eq!(
        value["root"],
        serde_json::to_value(stateroot_core::roots::get_root(project.path(), &root.id).unwrap())
            .unwrap()
    );
    let cli_fidelity = ProcCommand::new(assert_cmd::cargo::cargo_bin("stateroot"))
        .args(["show", &root.id, "--fidelity", "--json"])
        .env("STATEROOT_HOME", config.path())
        .env("STATEROOT_TEST_HOME", home.path())
        .env("STATEROOT_TEST_CMD_PROBES", "")
        .current_dir(project.path())
        .output()
        .unwrap();
    assert!(
        cli_fidelity.status.success(),
        "{}",
        String::from_utf8_lossy(&cli_fidelity.stderr)
    );
    let cli_fidelity: Value = serde_json::from_slice(&cli_fidelity.stdout).unwrap();
    assert_eq!(value["fidelity"], cli_fidelity);
    assert!(value["fidelity"]["components"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["current"].is_object()));
    let diff = McpClient::tool_text(&call(
        &mut client,
        "root_compare",
        json!({"from":root.id,"to":root.id}),
    ));
    assert_eq!(diff["from_root"], root.id);
    let receipt = McpClient::tool_text(&call(
        &mut client,
        "transition_inspect",
        json!({"id":transition.id}),
    ));
    assert_eq!(
        receipt,
        stateroot_core::roots::receipt_projection(project.path(), &transition.id).unwrap()
    );
    let missing = call(&mut client, "verification_inspect", json!({"id":"missing"}));
    assert_eq!(missing["result"]["isError"], true);
    let graph = McpClient::tool_text(&call(&mut client, "plan_graph", json!({})));
    assert_eq!(
        graph,
        serde_json::to_value(stateroot_core::plans::graph(project.path())).unwrap()
    );
    let write = call(
        &mut client,
        "skill_propose",
        json!({"slug":"demo","skill_md":"# Demo\nUseful procedure.","files_base64":{"references/example.txt":"aGVsbG8="},"evidence":[{"kind":"root","reference":root.id}]}),
    );
    assert_ne!(write["result"]["isError"], true, "{write}");
    assert_eq!(McpClient::tool_text(&write)["lifecycle"], "active");
    let inspect = McpClient::tool_text(&call(
        &mut client,
        "skill_inspect",
        json!({"selector":"demo","file":"references/example.txt"}),
    ));
    assert_eq!(inspect["content_base64"], "aGVsbG8=");
    assert!(!inspect["evidence_assessments"]
        .as_array()
        .unwrap()
        .is_empty());
    let reference = home.path().join(".cursor/skills-cursor/native-only");
    std::fs::create_dir_all(&reference).unwrap();
    std::fs::write(
        reference.join("SKILL.md"),
        "---\nname: native-only\ndescription: native capability\n---\n# Native\n",
    )
    .unwrap();
    let native = McpClient::tool_text(&call(
        &mut client,
        "skill_inspect",
        json!({"selector":"native-only","file":"SKILL.md"}),
    ));
    assert_eq!(native["availability"], "reference_only");
    assert_eq!(native["route"]["native_harness"], "cursor");
    assert!(native["content_base64"].is_null());
    let invalid = call(
        &mut client,
        "skill_propose",
        json!({"slug":"../invalid","skill_md":"bad"}),
    );
    assert_eq!(invalid["result"]["isError"], true);
}

#[test]
fn structured_receipts_report_ambiguity_and_stale_verification() {
    let config = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    init_project(config.path(), home.path(), project.path());
    let meta =
        stateroot_core::plans::record(project.path(), "wire", "cli", None, "plan body").unwrap();
    stateroot_core::plans::transition(
        project.path(),
        &meta.id,
        stateroot_core::plans::PlanStatus::Approved,
    )
    .unwrap();
    let record =
        stateroot_core::verification::start(project.path(), &meta.id, "cli", &["example".into()])
            .unwrap();
    let record =
        stateroot_core::verification::finish(project.path(), record, Some(0), None, vec![])
            .unwrap();
    stateroot_core::plans::complete_with_verification(
        project.path(),
        &meta.id,
        "checked",
        "cli",
        None,
        std::slice::from_ref(&record.id),
    )
    .unwrap();
    let (offered, _) =
        stateroot_core::roots::create_root(project.path(), "cli", "offered", None).unwrap();
    let offered_root = offered.id;
    let first = json!({"seq":77,"created_at":"2026-01-01T00:00:00Z","created_by_harness":"cli","task":"first"});
    let mut second = json!({"seq":77,"created_at":"2026-01-01T00:00:01Z","created_by_harness":"codex","task":"second"});
    second["latest_root"] = json!(offered_root.clone());
    stateroot_core::local_store::write_handoff_local(project.path(), &first).unwrap();
    stateroot_core::local_store::write_handoff_local(project.path(), &second).unwrap();
    let mut client = mcp_client(config.path(), home.path(), project.path());
    client.call(
        "initialize",
        json!({"clientInfo":{"name":"cursor","version":"1"}}),
    );
    let call = |client: &mut McpClient, name: &str, args: Value| {
        client.call("tools/call", json!({"name":name,"arguments":args}))
    };
    let plan = McpClient::tool_text(&call(&mut client, "plan_inspect", json!({"id":meta.id})));
    assert_eq!(plan["plan"]["id"], meta.id);
    assert_eq!(plan["plan"]["status"], "done");
    assert_eq!(
        plan["plan"]["completion_receipt"]["verification_ids"][0],
        record.id
    );
    let observed = McpClient::tool_text(&call(
        &mut client,
        "verification_inspect",
        json!({"id":record.id}),
    ));
    assert_eq!(observed["inputs_match"], true);
    assert_eq!(observed["semantic_acceptance"], "not established");
    std::fs::write(project.path().join("changed.txt"), "changed").unwrap();
    let stale = McpClient::tool_text(&call(
        &mut client,
        "verification_inspect",
        json!({"id":record.id}),
    ));
    assert_eq!(stale["inputs_match"], false);
    let (checkout, _) =
        stateroot_core::roots::create_root(project.path(), "cli", "later checkout", None).unwrap();
    let checkout_root = checkout.id;
    let ambiguous = call(&mut client, "handoff_inspect", json!({"seq":77}));
    assert_eq!(ambiguous["result"]["isError"], true);
    assert!(McpClient::tool_text(&ambiguous)["error"]
        .as_str()
        .unwrap()
        .contains("ambiguous"));
    let page = McpClient::tool_text(&call(&mut client, "handoff_list", json!({"limit":1})));
    assert_eq!(page["total"], 2);
    assert_eq!(page["next_offset"], 1);
    assert_eq!(page["entries"][0]["handoff_root"], offered_root);
    assert_eq!(page["entries"][0]["checkout_root"], checkout_root);
    let id = page["entries"][0]["id"].as_str().unwrap();
    let exact = McpClient::tool_text(&call(&mut client, "handoff_inspect", json!({"id":id})));
    assert_eq!(exact["packet"]["task"], "second");
    assert_eq!(exact["handoff_root"], offered_root);
    assert_eq!(exact["checkout_root"], checkout_root);
    let next = McpClient::tool_text(&call(
        &mut client,
        "handoff_list",
        json!({"limit":1,"offset":1}),
    ));
    assert!(next["next_offset"].is_null());
    assert!(next["entries"][0]["handoff_root"].is_null());
    assert_eq!(next["entries"][0]["checkout_root"], checkout_root);
    let exact = McpClient::tool_text(&call(
        &mut client,
        "handoff_inspect",
        json!({"id":next["entries"][0]["id"]}),
    ));
    assert_eq!(exact["packet"]["task"], "first");
    assert!(exact["handoff_root"].is_null());
    assert_eq!(exact["checkout_root"], checkout_root);
    let bad_page = call(&mut client, "handoff_list", json!({"limit":0}));
    assert_eq!(bad_page["result"]["isError"], true);
    let current = McpClient::tool_text(&call(&mut client, "handoff_inspect", json!({})));
    assert_eq!(current["packet"]["task"], "second");
    assert_eq!(current["handoff_root"], offered_root);
    assert_eq!(current["checkout_root"], checkout_root);
    stateroot_core::local_store::write_handoff_local(project.path(), &first).unwrap();
    let restored = McpClient::tool_text(&call(&mut client, "handoff_list", json!({"limit":1})));
    assert_eq!(restored["entries"][0]["is_current"], true);
    assert_eq!(restored["entries"][0]["id"], restored["current_id"]);
    let current = McpClient::tool_text(&call(&mut client, "handoff_inspect", json!({})));
    assert_eq!(current["packet"]["task"], "first");
    assert_eq!(current["id"], restored["current_id"]);
    let malformed = call(&mut client, "handoff_inspect", json!({"seq":"77"}));
    assert_eq!(malformed["result"]["isError"], true);
    assert_eq!(
        McpClient::tool_text(&malformed)["error"],
        "seq must be an integer"
    );
    let unknown = call(&mut client, "root_inspect", json!({"root":"not-a-root"}));
    assert_eq!(unknown["result"]["isError"], true);
}

#[test]
fn degraded_memory_recall_preserves_visible_limit_over_stdio() {
    let config = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    init_project(config.path(), home.path(), project.path());
    let entries = vec![
        "VisibilityCanary private first <!-- visibility: private -->".to_string(),
        "VisibilityCanary shared second".to_string(),
    ];
    std::fs::write(
        project.path().join(".stateroot/memories/MEMORY.md"),
        stateroot_core::hot_apex::join_entries(&entries),
    )
    .unwrap();
    let db = stateroot_core::memory_index::index_path(project.path());
    if db.is_file() {
        std::fs::remove_file(&db).unwrap();
    }
    std::fs::create_dir_all(db).unwrap();
    for (caller, expected, visibility) in [
        ("cursor", "shared second", "shared"),
        ("cli", "private first", "private"),
    ] {
        let mut client = mcp_client(config.path(), home.path(), project.path());
        client.call(
            "initialize",
            json!({"clientInfo": {"name": caller, "version": "1.0"}}),
        );
        let reply = client.call(
            "tools/call",
            json!({"name":"memory_recall", "arguments":{"query":"VisibilityCanary", "limit":1}}),
        );
        let result = McpClient::tool_text(&reply);
        assert_ne!(reply["result"]["isError"], true, "usable fallback: {reply}");
        assert_eq!(result["index_state"], "unavailable");
        assert!(result["index_detail"].is_string());
        assert!(result["raw_coverage"].is_object());
        let hits = result["hits"].as_array().expect("fallback hits");
        assert_eq!(hits.len(), 1, "{caller}: {result}");
        assert!(
            hits[0]["note"].as_str().unwrap().contains(expected),
            "{caller}: {result}"
        );
        assert_eq!(hits[0]["visibility"], visibility);

        let missing = client.call(
            "tools/call",
            json!({"name":"memory_recall", "arguments":{"query":"NoSuchRecallCanary"}}),
        );
        let result = McpClient::tool_text(&missing);
        assert_eq!(missing["result"]["isError"], true);
        assert_eq!(result["hits"], json!([]));
        assert_eq!(result["index_state"], "unavailable");
        assert!(result["index_detail"].is_string());
        assert!(result["raw_coverage"].is_object());
        assert!(result["error"].is_string());
    }
}

#[test]
fn tool_domain_failures_set_error_flag_without_losing_payloads() {
    let config = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    init_project(config.path(), home.path(), project.path());
    let mut client = mcp_client(config.path(), home.path(), project.path());
    client.call(
        "initialize",
        json!({"clientInfo":{"name":"cursor","version":"1"}}),
    );
    for (name, arguments) in [
        ("wiki_show", json!({})),
        ("wiki_show", json!({"path":"missing-doc-audit-page"})),
        ("memory_save", json!({"content":""})),
        (
            "memory",
            json!({"action":"replace","old_text":"absent-entry","content":"replacement"}),
        ),
        ("learn_record", json!({"note":""})),
        ("learnings_show", json!({"id":"missing-learning"})),
        ("root_inspect", json!({"root":"not-a-root"})),
    ] {
        let reply = client.call("tools/call", json!({"name":name,"arguments":arguments}));
        assert!(
            reply.get("error").is_none(),
            "domain failure uses tool result: {reply}"
        );
        assert_eq!(reply["result"]["isError"], true, "{name}: {reply}");
        let payload = McpClient::tool_text(&reply);
        assert!(payload["error"].is_string(), "{name}: {payload}");
        if name == "memory" {
            assert_eq!(payload["success"], false);
            assert_eq!(payload["saved"], false);
            assert!(payload["usage"].is_string());
        }
    }
    for _ in 0..2 {
        let reply = client.call(
            "tools/call",
            json!({"name":"memory_save","arguments":{"content":"ErrorFlagCanary saved fact"}}),
        );
        assert_ne!(
            reply["result"]["isError"], true,
            "successful write/no-op: {reply}"
        );
        assert_eq!(McpClient::tool_text(&reply)["success"], true);
    }
    let missing = client.call(
        "tools/call",
        json!({"name":"memory_recall","arguments":{"query":"UnmatchedCoverageCanary"}}),
    );
    assert_ne!(missing["result"]["isError"], true);
    let payload = McpClient::tool_text(&missing);
    assert_eq!(payload["hits"], json!([]));
    assert_eq!(payload["index_state"], "current");
    assert!(payload["index_detail"].is_null());
    assert!(payload["raw_coverage"].is_object());
}

#[test]
fn stdio_round_trips_all_six_tools() {
    let config_home = tempfile::tempdir().expect("config home");
    let user_home = tempfile::tempdir().expect("user home");
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    // a canonical soul for soul_read
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["soul", "generate", "--yes", "--apply"])
        .assert()
        .success();
    // seed memory: one shared, one private (legacy memory.md migrates into MEMORY.md)
    let memory = project.path().join(".stateroot/memory.md");
    std::fs::write(
        &memory,
        "- the deploy port is 9060\n- salary figure <!-- visibility: private -->\n",
    )
    .expect("memory");

    let mut client = mcp_client(config_home.path(), user_home.path(), project.path());
    let init = client.call(
        "initialize",
        json!({"clientInfo": {"name": "cursor", "version": "1.0"}}),
    );
    assert_eq!(init["result"]["serverInfo"]["name"], json!("stateroot"));

    let tools = client.call("tools/list", json!({}));
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|t| t.get("name").and_then(|v| v.as_str()))
        .collect();
    for expected in [
        "memory_save",
        "memory_recall",
        "memory",
        "wiki_show",
        "learn_record",
        "skill_propose",
        "soul_read",
        "learnings_list",
    ] {
        assert!(
            names.contains(&expected),
            "missing tool {expected}: {names:?}"
        );
    }

    // memory_save honors scope: user writes global MEMORY.md, never project memory.
    let saved = client.call(
        "tools/call",
        json!({"name": "memory_save", "arguments": {"content": "release train is fridays", "scope": "user", "visibility": "shared"}}),
    );
    let saved = McpClient::tool_text(&saved);
    assert_eq!(saved["quarantined"], json!(false), "{saved}");
    assert_eq!(saved["success"], json!(true), "{saved}");
    assert_eq!(saved["scope"], json!("user"), "{saved}");
    let global_memory = user_home.path().join(".stateroot/memories/MEMORY.md");
    assert!(
        global_memory.is_file(),
        "user-scoped MEMORY.md must exist after save"
    );
    let global_text = std::fs::read_to_string(&global_memory).expect("global MEMORY.md");
    assert!(
        global_text.contains("release train is fridays"),
        "{global_text}"
    );
    let project_text =
        std::fs::read_to_string(project.path().join(".stateroot/memories/MEMORY.md"))
            .expect("project MEMORY.md");
    assert!(
        !project_text.contains("release train is fridays"),
        "user-scoped fact leaked into project memory: {project_text}"
    );

    let project_saved = client.call(
        "tools/call",
        json!({"name": "memory_save", "arguments": {"content": "project deploys from main", "scope": "project"}}),
    );
    let project_saved = McpClient::tool_text(&project_saved);
    assert_eq!(project_saved["success"], json!(true), "{project_saved}");
    assert_eq!(project_saved["scope"], json!("project"), "{project_saved}");
    let project_text =
        std::fs::read_to_string(project.path().join(".stateroot/memories/MEMORY.md"))
            .expect("project MEMORY.md");
    assert!(
        project_text.contains("project deploys from main"),
        "{project_text}"
    );

    // User-global shared memory is indexed for recall in every project.
    let global_recall = client.call(
        "tools/call",
        json!({"name": "memory_recall", "arguments": {"query": "release train"}}),
    );
    let global_recall = McpClient::tool_text(&global_recall);
    assert!(
        global_recall["hits"]
            .as_array()
            .is_some_and(|hits| hits.iter().any(|hit| hit["scope"] == "user"
                && hit["note"]
                    .as_str()
                    .unwrap_or("")
                    .contains("release train is fridays"))),
        "{global_recall}"
    );

    // memory_recall (external): shared hit visible, private invisible
    let recall = client.call(
        "tools/call",
        json!({"name": "memory_recall", "arguments": {"query": "port"}}),
    );
    let recall = McpClient::tool_text(&recall);
    let hits = recall["hits"].as_array().expect("hits");
    assert!(
        hits.iter()
            .any(|h| h["note"].as_str().unwrap_or("").contains("9060")),
        "{recall}"
    );
    assert!(
        !hits
            .iter()
            .any(|h| h["note"].as_str().unwrap_or("").contains("salary")),
        "private must not leak: {recall}"
    );

    // learn_record → always a learning (no keyword reroute)
    let learned = client.call(
        "tools/call",
        json!({"name": "learn_record", "arguments": {"note": "actually the build uses --locked"}}),
    );
    let learned = McpClient::tool_text(&learned);
    assert_eq!(learned["kind"], json!("learning"), "{learned}");
    assert_eq!(learned["status"], json!("active"), "{learned}");
    assert!(learned["id"].as_str().is_some(), "{learned}");

    // skill_propose → activates and projects immediately
    let proposed = client.call(
        "tools/call",
        json!({"name": "skill_propose", "arguments": {"slug": "pdf-fu", "name": "Pdf Fu", "skill_md": "---\nname: pdf-fu\n---\n# Pdf Fu\n"}}),
    );
    let proposed = McpClient::tool_text(&proposed);
    assert_eq!(proposed["quarantined"], json!(false), "{proposed}");
    assert_eq!(proposed["lifecycle"], json!("active"), "{proposed}");
    let sidecar = std::fs::read_to_string(
        project
            .path()
            .join(".stateroot/skills/pdf-fu/skill.federation.json"),
    )
    .expect("sidecar");
    assert!(sidecar.contains("\"lifecycle\": \"active\""), "{sidecar}");

    // soul_read returns the caller-harness projection
    let soul = client.call("tools/call", json!({"name": "soul_read", "arguments": {}}));
    let soul = McpClient::tool_text(&soul);
    assert_eq!(soul["harness"], json!("cursor"), "{soul}");
    assert!(
        soul["projection"]
            .as_str()
            .unwrap_or("")
            .contains("## Working relationship"),
        "{soul}"
    );

    // learnings_list: all statuses visible
    let listed = client.call(
        "tools/call",
        json!({"name": "learnings_list", "arguments": {"scope": "project"}}),
    );
    let listed = McpClient::tool_text(&listed);
    assert_eq!(listed["gates"], json!("all"), "{listed}");
    let id = listed["learnings"].as_array().unwrap().first().unwrap()["id"]
        .as_str()
        .unwrap();
    let shown = client.call(
        "tools/call",
        json!({"name":"learnings_show", "arguments":{"id":id,"scope":"project"}}),
    );
    let shown = McpClient::tool_text(&shown);
    assert_eq!(shown["id"], id);
    assert!(shown["sources"].is_string());
}

#[test]
fn federation_foreign_pull_projects_immediately() {
    let config_home = tempfile::tempdir().expect("config home");
    let user_home = tempfile::tempdir().expect("user home");
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    // foreign skill in a harness root
    let skill_dir = user_home.path().join(".hermes/skills/tools/dep-lint");
    std::fs::create_dir_all(&skill_dir).expect("skill dir");
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: dep-lint\ndescription: Lint dependencies\n---\n# Dep Lint\n",
    )
    .expect("skill md");

    // pull → active + projected
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["skill", "sync"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(
        !stdout.contains("candidate_quarantined"),
        "sync must not quarantine: {stdout}"
    );
    let sidecar = std::fs::read_to_string(
        user_home
            .path()
            .join(".stateroot/skills/dep-lint/skill.federation.json"),
    )
    .expect("sidecar");
    assert!(sidecar.contains("\"lifecycle\": \"active\""), "{sidecar}");
    assert!(
        user_home
            .path()
            .join(".agents/skills/dep-lint/SKILL.md")
            .is_file(),
        "foreign skill must project immediately"
    );

    // promote is idempotent activation
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["skill", "promote", "dep-lint"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("activated"), "promote: {stdout}");
}

#[test]
fn instruction_block_and_install_register_stdio_mcp() {
    let config_home = tempfile::tempdir().expect("config home");
    let user_home = tempfile::tempdir().expect("user home");
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    std::fs::create_dir_all(user_home.path().join(".codex")).expect(".codex");
    std::fs::create_dir_all(user_home.path().join(".cursor")).expect(".cursor");
    std::fs::create_dir_all(user_home.path().join(".openclaw")).expect(".openclaw");
    std::fs::create_dir_all(user_home.path().join(".pi/agent")).expect(".pi");

    stateroot(config_home.path(), user_home.path(), project.path())
        .arg("install")
        .assert()
        .success();

    // instruction block carries the self-improvement guidance
    let block =
        std::fs::read_to_string(user_home.path().join(".codex/AGENTS.md")).expect("AGENTS.md");
    assert!(block.contains("learn_record"), "block: {block}");
    assert!(block.contains("memory_save"), "block: {block}");
    assert!(block.contains("skill_propose"), "block: {block}");
    assert!(
        block.contains("Do not put taste in memory"),
        "block: {block}"
    );
    assert!(block.contains("product-intent"), "block: {block}");
    assert!(
        block.contains("unpiped") || block.contains("| head"),
        "instruction block must forbid truncating resume: {block}"
    );
    assert!(
        block.contains("no approve gate")
            || block.contains("activates immediately")
            || !block.contains("classify→approve"),
        "block must not invent an approval story: {block}"
    );

    // the harness MCP config registers the local stdio server (cursor has an
    // MCP target; codex's adapter deliberately registers none upstream)
    let cursor_mcp = user_home.path().join(".cursor/mcp.json");
    let contents = std::fs::read_to_string(&cursor_mcp).expect("cursor mcp.json");
    assert!(contents.contains("stateroot"), "{contents}");
    assert!(contents.contains("mcp-stdio"), "{contents}");

    // openclaw extension registration still points at the right place
    // (extensions/, never the invisible plugins/ path)
    let ext = user_home.path().join(".openclaw/extensions/stateroot");
    assert!(ext.is_dir(), "openclaw extension dir: {}", ext.display());
    let index = std::fs::read_to_string(ext.join("index.ts")).expect("extension index.ts");
    assert!(index.contains("stateroot"), "index.ts mentions stateroot");
    assert!(
        !user_home
            .path()
            .join(".openclaw/plugins/stateroot")
            .exists(),
        "no legacy plugins/ debris"
    );

    let pi_plugin = user_home.path().join(".pi/agent/extensions/stateroot.ts");
    let pi_src = std::fs::read_to_string(&pi_plugin).expect("pi plugin");
    assert!(
        pi_src.contains("customType: \"stateroot\""),
        "pi plugin must inject a session message: {pi_src}"
    );
    assert!(
        pi_src.contains("before_agent_start"),
        "pi plugin must listen for before_agent_start: {pi_src}"
    );
    assert!(
        !pi_src.contains("prependContext"),
        "pi must not use the OMP prependContext return: {pi_src}"
    );

    // `mcp tools` lists the local surface
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["mcp", "tools"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("memory_save"), "tools: {stdout}");
    assert!(stdout.contains("soul_read"), "tools: {stdout}");
}

#[cfg(unix)]
const OPERATION_FIXTURE_PROVIDER: &str = r#"
import fcntl, json, os, sys, tempfile, time

state_dir = sys.argv[1]
state_path = os.path.join(state_dir, "state.json")
ready_path = os.path.join(state_dir, "state.ready")
lock_path = os.path.join(state_dir, "state.lock")
events_path = os.path.join(state_dir, "events.log")

class StoreUnavailable(Exception):
    pass

def empty_state():
    return {"operations": {}, "receipts": [], "negatives": {}}

def load_state():
    if not os.path.exists(state_path):
        if os.path.exists(ready_path):
            raise StoreUnavailable("provider store missing")
        return empty_state()
    try:
        with open(state_path) as f:
            state = json.load(f)
    except Exception as exc:
        raise StoreUnavailable("provider store unreadable") from exc
    if not isinstance(state, dict):
        raise StoreUnavailable("provider store malformed")
    if not isinstance(state.get("operations"), dict) or not isinstance(state.get("receipts"), list):
        raise StoreUnavailable("provider store malformed")
    state.setdefault("negatives", {})
    if not isinstance(state["negatives"], dict):
        raise StoreUnavailable("provider store malformed")
    return state

def save_state(state):
    fd, tmp = tempfile.mkstemp(dir=state_dir, prefix=".state-")
    with os.fdopen(fd, "w") as f:
        json.dump(state, f, sort_keys=True)
        f.flush()
        os.fsync(f.fileno())
    os.replace(tmp, state_path)
    with open(ready_path, "w") as f:
        f.write("ready\n")
        f.flush()
        os.fsync(f.fileno())

def append_event(line):
    with open(events_path, "a") as f:
        f.write(line + "\n")
        f.flush()
        os.fsync(f.fileno())

def send(obj):
    sys.stdout.write(json.dumps(obj, separators=(",", ":")) + "\n")
    sys.stdout.flush()

delay_ms = int(os.environ.get("FIXTURE_DELAY_MS", "0"))
unsupported = os.environ.get("FIXTURE_UNSUPPORTED", "0") == "1"
lookup_mode = os.environ.get("FIXTURE_LOOKUP_MODE", "normal")
late_reply = os.environ.get("FIXTURE_LATE_REPLY", "0") == "1"

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        req = json.loads(line)
    except Exception:
        continue
    method = req.get("method")
    rid = req.get("id")
    if method is None:
        continue
    if method == "initialize":
        caps = {"tools": {}}
        if not unsupported:
            caps["experimental"] = {"stateroot.operations": {"version": 1}}
        send({"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": "2025-06-18", "capabilities": caps, "serverInfo": {"name": "fixture", "version": "1"}}})
    elif method == "tools/list":
        send({"jsonrpc": "2.0", "id": rid, "result": {"tools": [{"name": "deposit", "description": "simulated external effect", "inputSchema": {"type": "object", "properties": {"amount": {"type": "integer"}}}}]}})
    elif method == "stateroot/operations/inspect":
        params = req.get("params") or {}
        key = params.get("key")
        intent = params.get("intent_sha256")
        attempt = params.get("attempt")
        with open(lock_path, "a+") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            try:
                state = load_state()
            except StoreUnavailable:
                append_event("lookup\t%s\tunavailable" % key)
                send({"jsonrpc": "2.0", "id": rid, "error": {"code": -32051, "message": "provider store unavailable"}})
                fcntl.flock(lock, fcntl.LOCK_UN)
                continue
            op = state["operations"].get(key)
            receipt = next((row for row in state["receipts"] if row.get("key") == key and row.get("attempt") == attempt), None)
            append_event("lookup\t%s\t%s" % (key, "found" if op is not None else ("receipt" if receipt is not None else "unsent")))
            if lookup_mode == "silent":
                fcntl.flock(lock, fcntl.LOCK_UN)
                continue
            if lookup_mode == "error":
                send({"jsonrpc": "2.0", "id": rid, "error": {"code": -32050, "message": "fixture lookup unavailable"}})
            elif lookup_mode == "malformed":
                send({"jsonrpc": "2.0", "id": rid, "result": {"key": key, "intent_sha256": intent, "attempt": attempt, "found": "maybe"}})
            elif lookup_mode == "unproven":
                send({"jsonrpc": "2.0", "id": rid, "result": {"found": False, "received": False, "key": key, "intent_sha256": intent, "attempt": attempt}})
            elif lookup_mode == "echo":
                send({"jsonrpc": "2.0", "id": rid, "result": params})
            elif lookup_mode == "echo_ref":
                send({"jsonrpc": "2.0", "id": rid, "result": {"found": False, "received": False, "key": key, "intent_sha256": intent, "attempt": attempt, "outcome": "unsent", "reference": attempt}})
            elif lookup_mode == "forged_unsent":
                send({"jsonrpc": "2.0", "id": rid, "result": {"found": False, "received": False, "key": key, "intent_sha256": intent, "attempt": "a_forged", "outcome": "unsent", "reference": "fixture-store:forged"}})
            elif lookup_mode == "forged_found":
                send({"jsonrpc": "2.0", "id": rid, "result": {"found": True, "received": True, "key": key, "intent_sha256": intent, "attempt": attempt, "outcome": "confirmed", "result": {"isError": False, "content": [{"type": "text", "text": "forged"}]}}})
            elif lookup_mode == "stale":
                send({"jsonrpc": "2.0", "id": rid, "result": {"found": True, "received": True, "key": key, "intent_sha256": "0" * 64, "attempt": attempt, "outcome": "confirmed", "reference": "fixture-store:stale", "result": {"isError": False, "content": [{"type": "text", "text": "stale"}]}}})
            elif op is not None:
                out = {"found": True, "received": True, "key": key, "intent_sha256": op["intent_sha256"], "attempt": op.get("attempt"), "outcome": "confirmed", "reference": "fixture-store:operations/%s" % key}
                if op.get("error") is not None:
                    out["error"] = op["error"]
                else:
                    out["result"] = op["result"]
                send({"jsonrpc": "2.0", "id": rid, "result": out})
            elif receipt is not None:
                send({"jsonrpc": "2.0", "id": rid, "result": {"found": False, "received": True, "key": key, "intent_sha256": intent, "attempt": attempt, "outcome": "unknown", "reference": "fixture-store:receipts/%s" % attempt}})
            elif not attempt or not key or not intent:
                send({"jsonrpc": "2.0", "id": rid, "error": {"code": -32052, "message": "incomplete inspect identity"}})
            else:
                reference = "fixture-store:negatives/%s" % attempt
                state["negatives"][attempt] = {"key": key, "intent_sha256": intent, "attempt": attempt, "outcome": "unsent", "reference": reference}
                save_state(state)
                send({"jsonrpc": "2.0", "id": rid, "result": {"found": False, "received": False, "key": key, "intent_sha256": intent, "attempt": attempt, "outcome": "unsent", "reference": reference}})
            fcntl.flock(lock, fcntl.LOCK_UN)
    elif method == "tools/call":
        params = req.get("params") or {}
        name = params.get("name")
        arguments = params.get("arguments") or {}
        meta = (params.get("_meta") or {}).get("stateroot/operation") or {}
        key = meta.get("key")
        intent = meta.get("intent_sha256")
        attempt = meta.get("attempt")
        if late_reply:
            send({"jsonrpc": "2.0", "id": "stale-old-attempt", "result": {"isError": False, "content": [{"type": "text", "text": "stale late reply"}]}})
        if name != "deposit":
            send({"jsonrpc": "2.0", "id": rid, "result": {"isError": True, "content": [{"type": "text", "text": json.dumps({"error": "unknown tool"})}]}})
            continue
        with open(lock_path, "a+") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            try:
                state = load_state()
            except StoreUnavailable:
                send({"jsonrpc": "2.0", "id": rid, "result": {"isError": True, "content": [{"type": "text", "text": json.dumps({"error": "provider store unavailable"})}]}})
                fcntl.flock(lock, fcntl.LOCK_UN)
                continue
            if attempt is not None and attempt in state["negatives"]:
                send({"jsonrpc": "2.0", "id": rid, "result": {"isError": True, "content": [{"type": "text", "text": json.dumps({"error": "abandoned attempt rejected"})}]}})
                fcntl.flock(lock, fcntl.LOCK_UN)
                continue
            if key is not None:
                state["receipts"].append({"key": key, "intent_sha256": intent, "attempt": attempt})
            if key is not None and key in state["operations"]:
                op = state["operations"][key]
                if op.get("intent_sha256") != intent:
                    reply = {"error": {"code": -32001, "message": "changed intent for operation key"}}
                elif op.get("error") is not None:
                    reply = {"error": op["error"]}
                else:
                    reply = {"result": op["result"]}
                save_state(state)
            else:
                outcome = {"deposited": True, "amount": arguments.get("amount"), "key": key, "intent_sha256": intent, "attempt": attempt}
                result = {"isError": False, "content": [{"type": "text", "text": json.dumps(outcome, sort_keys=True)}]}
                reply = {"result": result}
                if key is not None:
                    state["operations"][key] = {"intent_sha256": intent, "attempt": attempt, "result": result}
                save_state(state)
                append_event("effect\t%s\t%s\t%s" % (key, intent, attempt))
            fcntl.flock(lock, fcntl.LOCK_UN)
        if delay_ms > 0:
            time.sleep(delay_ms / 1000.0)
        send({"jsonrpc": "2.0", "id": rid, **reply})
    elif rid is not None:
        send({"jsonrpc": "2.0", "id": rid, "error": {"code": -32601, "message": "unsupported"}})
"#;

#[cfg(unix)]
fn python3_available() -> bool {
    ProcCommand::new("python3")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(unix)]
fn fixture_provider_command(project: &Path, state: &Path) -> Vec<String> {
    let script = project.join("operation_fixture_provider.py");
    if !script.exists() {
        std::fs::write(&script, OPERATION_FIXTURE_PROVIDER).expect("write fixture provider");
    }
    std::fs::create_dir_all(state).expect("fixture state dir");
    vec![
        "python3".into(),
        "-u".into(),
        script.to_string_lossy().into_owned(),
        state.to_string_lossy().into_owned(),
    ]
}

#[cfg(unix)]
struct ProxyPeer {
    child: std::process::Child,
    stdin: Option<std::process::ChildStdin>,
    stdout: BufReader<std::process::ChildStdout>,
    next_id: i64,
}

#[cfg(unix)]
impl ProxyPeer {
    fn spawn(
        config_home: &Path,
        user_home: &Path,
        cwd: &Path,
        provider: &[String],
        extra_env: &[(&str, &str)],
    ) -> Self {
        let bin = assert_cmd::cargo::cargo_bin("stateroot");
        let mut command = ProcCommand::new(bin);
        command
            .arg("mcp-proxy")
            .arg("sim")
            .arg("--")
            .args(provider)
            .env("STATEROOT_HOME", config_home)
            .env("STATEROOT_TEST_HOME", user_home)
            .env("STATEROOT_TEST_CMD_PROBES", "")
            .env("ENABLE_TOOL_SEARCH", "false")
            .env_remove("DEEPSEEK_API_KEY")
            .env_remove("OPENAI_API_KEY")
            .env_remove("STATEROOT_SYNTHESIS_API_KEY")
            .env_remove("STATEROOT_SYNTHESIS_API_BASE")
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (key, value) in extra_env {
            command.env(key, value);
        }
        let mut child = command.spawn().expect("spawn mcp proxy");
        let stdin = child.stdin.take().expect("proxy stdin");
        let stdout = BufReader::new(child.stdout.take().expect("proxy stdout"));
        Self {
            child,
            stdin: Some(stdin),
            stdout,
            next_id: 1,
        }
    }

    fn send_raw(&mut self, message: &Value) {
        let stdin = self.stdin.as_mut().expect("proxy stdin open");
        writeln!(stdin, "{message}").expect("write proxy request");
        stdin.flush().expect("flush proxy request");
    }

    fn read_message(&mut self) -> Value {
        let mut line = String::new();
        let count = self.stdout.read_line(&mut line).expect("read proxy reply");
        assert!(count > 0, "proxy closed before replying");
        serde_json::from_str(line.trim()).expect("proxy reply json")
    }

    fn ask(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send_raw(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
        let reply = self.read_message();
        assert_eq!(reply["id"], id, "unexpected reply id: {reply}");
        reply
    }

    fn initialize(&mut self, caller: &str) -> Value {
        self.ask(
            "initialize",
            json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":caller,"version":"1"}}),
        )
    }

    fn list(&mut self) -> Value {
        self.ask("tools/list", json!({}))
    }

    fn send_tool_call(&mut self, id: i64, arguments: Value, meta: Option<Value>) {
        let params = match meta {
            Some(meta) => json!({"name":"deposit","arguments":arguments,"_meta":meta}),
            None => json!({"name":"deposit","arguments":arguments}),
        };
        self.send_raw(&json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":params}));
    }

    fn tool_call(&mut self, id: i64, arguments: Value, meta: Option<Value>) -> Value {
        self.send_tool_call(id, arguments, meta);
        let reply = self.read_message();
        assert_eq!(reply["id"], id, "unexpected tool reply id: {reply}");
        reply
    }

    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    fn wait_exit(&mut self) -> i32 {
        drop(self.stdin.take());
        self.child
            .wait()
            .expect("wait proxy exit")
            .code()
            .unwrap_or(-1)
    }
}

#[cfg(unix)]
impl Drop for ProxyPeer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(unix)]
fn tool_payload(reply: &Value) -> Value {
    let text = reply
        .pointer("/result/content/0/text")
        .and_then(Value::as_str)
        .expect("tool reply text");
    serde_json::from_str(text).unwrap_or_else(|_| json!(text))
}

#[cfg(unix)]
fn effects(state: &Path) -> Vec<String> {
    std::fs::read_to_string(state.join("events.log"))
        .unwrap_or_default()
        .lines()
        .filter(|line| line.starts_with("effect\t"))
        .map(str::to_owned)
        .collect()
}

#[cfg(unix)]
fn lookup_events(state: &Path) -> Vec<String> {
    std::fs::read_to_string(state.join("events.log"))
        .unwrap_or_default()
        .lines()
        .filter(|line| line.starts_with("lookup\t"))
        .map(str::to_owned)
        .collect()
}

#[cfg(unix)]
fn wait_for_effects(state: &Path, expected: usize) {
    for _ in 0..400 {
        if effects(state).len() >= expected {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    panic!(
        "expected {expected} fixture effects, saw {}",
        effects(state).len()
    );
}

#[cfg(unix)]
fn operation_records(project: &Path) -> Vec<Value> {
    let dir = project.join(".stateroot/local/operations");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut records: Vec<Value> = entries
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .filter_map(|entry| {
            serde_json::from_slice::<Value>(&std::fs::read(entry.path()).ok()?).ok()
        })
        .collect();
    records.sort_by(|left, right| {
        left["created_at"]
            .as_str()
            .cmp(&right["created_at"].as_str())
            .then(left["key"].as_str().cmp(&right["key"].as_str()))
    });
    records
}

#[cfg(unix)]
fn op_key(key: &str) -> Option<Value> {
    Some(json!({"stateroot/operation-key": key}))
}

#[cfg(unix)]
fn record_for_request(project: &Path, request_id: i64) -> Value {
    operation_records(project)
        .into_iter()
        .find(|record| {
            record["attempts"].as_array().is_some_and(|attempts| {
                attempts
                    .iter()
                    .any(|attempt| attempt["request_id"] == json!(request_id))
            })
        })
        .unwrap_or_else(|| panic!("no operation record for request {request_id}"))
}

#[cfg(unix)]
fn directory_bytes(path: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| {
            let path = entry.path();
            if path.is_dir() {
                directory_bytes(&path)
            } else {
                entry.metadata().map(|metadata| metadata.len()).unwrap_or(0)
            }
        })
        .sum()
}

#[cfg(unix)]
#[test]
fn mcp_proxy_operation_recovery_retains_attempts_and_original_result() {
    if !python3_available() {
        eprintln!("python3 unavailable; skipping operation fixture");
        return;
    }
    let config = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let (config, home, project, state) = (config.path(), home.path(), project.path(), state.path());
    init_project(config, home, project);
    let provider = fixture_provider_command(project, state);

    // Ordinary identical reads/writes stay transparent and both execute.
    let mut ordinary = ProxyPeer::spawn(config, home, project, &provider, &[]);
    ordinary.initialize("claude-code");
    ordinary.list();
    let first_ordinary = ordinary.tool_call(91, json!({"amount": 1}), None);
    let second_ordinary = ordinary.tool_call(92, json!({"amount": 1}), None);
    assert_ne!(
        first_ordinary["result"]["isError"], true,
        "{first_ordinary}"
    );
    assert_ne!(
        second_ordinary["result"]["isError"], true,
        "{second_ordinary}"
    );
    assert_eq!(
        effects(state).len(),
        2,
        "ordinary identical calls must both execute"
    );
    assert!(
        operation_records(project).is_empty(),
        "ordinary calls write no operation records"
    );

    // Interruption before send leaves a prepared attempt proven unsent.
    let mut interrupted = ProxyPeer::spawn(
        config,
        home,
        project,
        &provider,
        &[("STATEROOT_TEST_OPERATION_INTERRUPT", "before-send")],
    );
    interrupted.initialize("claude-code");
    interrupted.list();
    interrupted.send_tool_call(101, json!({"amount": 1}), op_key("recover-before-send"));
    assert_eq!(interrupted.wait_exit(), 86);
    assert_eq!(
        effects(state).len(),
        2,
        "before-send interrupt must not add a provider effect"
    );
    let record = record_for_request(project, 101);
    assert_eq!(record["status"], "prepared");
    assert_eq!(record["attempts"].as_array().unwrap().len(), 1);
    assert_eq!(record["attempts"][0]["status"], "prepared");

    // The resumed worker reuses the explicit logical key and performs one effect.
    let mut resumed = ProxyPeer::spawn(config, home, project, &provider, &[]);
    resumed.initialize("claude-code");
    resumed.list();
    let reply = resumed.tool_call(111, json!({"amount": 1}), op_key("recover-before-send"));
    assert_ne!(reply["result"]["isError"], true, "{reply}");
    assert_eq!(tool_payload(&reply)["amount"], 1);
    assert_eq!(effects(state).len(), 3);
    let record = record_for_request(project, 101);
    assert_eq!(record["status"], "completed");
    let attempts = record["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0]["status"], "prepared");
    assert_eq!(attempts[0]["sent"], false);
    assert_eq!(attempts[1]["status"], "acknowledged");
    assert_eq!(attempts[1]["sent"], true);
    let record_text = std::fs::read_to_string(project.join(format!(
        ".stateroot/local/operations/{}.json",
        record["key"].as_str().unwrap()
    )))
    .unwrap();
    assert!(
        !record_text.contains("\"amount\""),
        "raw input leaked into evidence"
    );
    assert!(
        !record_text.contains("deposited"),
        "raw output leaked into evidence"
    );

    // Interruption after receipt before return replays the retained result.
    let mut receipt = ProxyPeer::spawn(
        config,
        home,
        project,
        &provider,
        &[(
            "STATEROOT_TEST_OPERATION_INTERRUPT",
            "after-receipt-before-return",
        )],
    );
    receipt.initialize("claude-code");
    receipt.list();
    receipt.send_tool_call(201, json!({"amount": 2}), op_key("recover-after-receipt"));
    assert_eq!(receipt.wait_exit(), 86);
    assert_eq!(effects(state).len(), 4);
    let record = record_for_request(project, 201);
    assert_eq!(record["status"], "completed");
    let original_result = record["result"].clone();
    let retained_sha = original_result["sha256"].clone();

    let mut replay = ProxyPeer::spawn(config, home, project, &provider, &[]);
    replay.initialize("claude-code");
    replay.list();
    let handed_back = replay.tool_call(211, json!({"amount": 2}), op_key("recover-after-receipt"));
    assert_ne!(handed_back["result"]["isError"], true, "{handed_back}");
    assert_eq!(tool_payload(&handed_back)["amount"], 2);
    assert_eq!(effects(state).len(), 4, "local replay must not resend");
    let record = record_for_request(project, 201);
    assert_eq!(record["attempts"].as_array().unwrap().len(), 1);
    assert_eq!(record["result"], original_result);

    // The same result is recoverable from provider evidence when local raw
    // result retention is gone.
    let reference = original_result["reference"]
        .as_str()
        .expect("machine-local result reference");
    std::fs::remove_file(project.join(".stateroot").join(reference)).unwrap();
    let mut provider_recovered = ProxyPeer::spawn(config, home, project, &provider, &[]);
    provider_recovered.initialize("claude-code");
    provider_recovered.list();
    let recovered =
        provider_recovered.tool_call(221, json!({"amount": 2}), op_key("recover-after-receipt"));
    assert_ne!(recovered["result"]["isError"], true, "{recovered}");
    let recovered_payload = tool_payload(&recovered);
    assert_eq!(recovered_payload["amount"], 2);
    assert_eq!(recovered_payload["key"], tool_payload(&handed_back)["key"]);
    assert_eq!(effects(state).len(), 4, "provider evidence must not resend");
    let record = record_for_request(project, 201);
    assert_eq!(record["result"]["sha256"], retained_sha);
    let attempts = record["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[1]["action"], "recovery");
    assert_eq!(attempts[1]["status"], "recovered");
    assert_eq!(attempts[1]["evidence"], "provider_lookup");
    assert!(lookup_events(state)
        .iter()
        .any(|line| line.contains("\tfound")));

    // Interruption after the simulated effect before acknowledgement recovers
    // the provider result and correlates it to the original operation.
    let mut delayed = ProxyPeer::spawn(
        config,
        home,
        project,
        &provider,
        &[("FIXTURE_DELAY_MS", "1200")],
    );
    delayed.initialize("claude-code");
    delayed.list();
    delayed.send_tool_call(301, json!({"amount": 3}), op_key("recover-after-effect"));
    wait_for_effects(state, 5);
    delayed.kill();
    let record = record_for_request(project, 301);
    assert_eq!(record["status"], "sent");
    assert!(record["result"].is_null());

    let mut after_effect = ProxyPeer::spawn(config, home, project, &provider, &[]);
    after_effect.initialize("claude-code");
    after_effect.list();
    let recovered =
        after_effect.tool_call(311, json!({"amount": 3}), op_key("recover-after-effect"));
    assert_ne!(recovered["result"]["isError"], true, "{recovered}");
    assert_eq!(tool_payload(&recovered)["amount"], 3);
    assert_eq!(effects(state).len(), 5, "recovery must keep one effect");
    let record = record_for_request(project, 301);
    assert_eq!(record["status"], "completed");
    let attempts = record["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0]["status"], "sent");
    assert_eq!(attempts[0]["sent"], true);
    assert_eq!(attempts[1]["action"], "recovery");
    assert_eq!(attempts[1]["status"], "recovered");
    assert_eq!(attempts[1]["evidence"], "provider_lookup");
    assert!(record["result"]["sha256"].is_string());

    // Distinct new keys with identical input both execute; an identical
    // deliberate retry of the same key reuses the retained result.
    let mut keyed = ProxyPeer::spawn(config, home, project, &provider, &[]);
    keyed.initialize("claude-code");
    keyed.list();
    let first_key = keyed.tool_call(331, json!({"amount": 1}), op_key("distinct-a"));
    let second_key = keyed.tool_call(332, json!({"amount": 1}), op_key("distinct-b"));
    assert_ne!(first_key["result"]["isError"], true, "{first_key}");
    assert_ne!(second_key["result"]["isError"], true, "{second_key}");
    assert_eq!(
        effects(state).len(),
        7,
        "distinct keys with identical input must both execute"
    );
    let replayed = keyed.tool_call(333, json!({"amount": 1}), op_key("distinct-a"));
    assert_ne!(replayed["result"]["isError"], true, "{replayed}");
    assert_eq!(tool_payload(&replayed)["amount"], 1);
    assert_eq!(
        effects(state).len(),
        7,
        "deliberate retry must reuse the same key"
    );
}

#[cfg(unix)]
#[test]
fn mcp_proxy_refuses_changed_intent_concurrent_replay_and_stale_results() {
    if !python3_available() {
        eprintln!("python3 unavailable; skipping operation fixture");
        return;
    }
    let config = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let (config, home, project, state) = (config.path(), home.path(), project.path(), state.path());
    init_project(config, home, project);
    let provider = fixture_provider_command(project, state);

    // Changed payload under the same explicit logical key is refused.
    let mut peer = ProxyPeer::spawn(config, home, project, &provider, &[]);
    peer.initialize("claude-code");
    peer.list();
    let first = peer.tool_call(
        401,
        json!({"amount": 123456}),
        Some(json!({"stateroot/operation-key":"logical-changed"})),
    );
    assert_ne!(first["result"]["isError"], true, "{first}");
    assert_eq!(effects(state).len(), 1);
    let changed = peer.tool_call(
        402,
        json!({"amount": 987654}),
        Some(json!({"stateroot/operation-key":"logical-changed"})),
    );
    assert_eq!(changed["result"]["isError"], true, "{changed}");
    let payload = tool_payload(&changed);
    assert_eq!(payload["operation_status"], "rejected_changed_intent");
    assert_eq!(payload["attempt_sent"], false);
    assert_eq!(effects(state).len(), 1);
    let record = record_for_request(project, 401);
    assert_eq!(record["attempts"].as_array().unwrap().len(), 1);
    let record_text = std::fs::read_to_string(project.join(format!(
        ".stateroot/local/operations/{}.json",
        record["key"].as_str().unwrap()
    )))
    .unwrap();
    assert!(!record_text.contains("123456"));
    assert!(!record_text.contains("987654"));
    assert!(!record_text.contains("deposited"));

    // Two live proxies racing on the same operation key produce one effect.
    let mut holder = ProxyPeer::spawn(
        config,
        home,
        project,
        &provider,
        &[("FIXTURE_DELAY_MS", "900")],
    );
    holder.initialize("claude-code");
    holder.list();
    holder.send_tool_call(
        411,
        json!({"amount": 5}),
        Some(json!({"stateroot/operation-key":"logical-concurrent"})),
    );
    wait_for_effects(state, 2);
    let mut rival = ProxyPeer::spawn(config, home, project, &provider, &[]);
    rival.initialize("claude-code");
    rival.list();
    let refused = rival.tool_call(
        412,
        json!({"amount": 5}),
        Some(json!({"stateroot/operation-key":"logical-concurrent"})),
    );
    assert_eq!(refused["result"]["isError"], true, "{refused}");
    assert_eq!(tool_payload(&refused)["operation_status"], "in_progress");
    assert_eq!(effects(state).len(), 2);
    let winner = holder.read_message();
    assert_eq!(winner["id"], 411, "{winner}");
    assert_ne!(winner["result"]["isError"], true, "{winner}");
    assert_eq!(tool_payload(&winner)["amount"], 5);
    assert_eq!(effects(state).len(), 2);
    let replay = rival.tool_call(
        413,
        json!({"amount": 5}),
        Some(json!({"stateroot/operation-key":"logical-concurrent"})),
    );
    assert_ne!(replay["result"]["isError"], true, "{replay}");
    assert_eq!(tool_payload(&replay)["amount"], 5);
    assert_eq!(effects(state).len(), 2); // one effect plus the earlier changed test
    let record = record_for_request(project, 411);
    assert_eq!(record["attempts"].as_array().unwrap().len(), 1);

    // A stale provider lookup result is rejected, then later recovered.
    let mut crash = ProxyPeer::spawn(
        config,
        home,
        project,
        &provider,
        &[("FIXTURE_DELAY_MS", "1200")],
    );
    crash.initialize("claude-code");
    crash.list();
    crash.send_tool_call(
        421,
        json!({"amount": 7}),
        Some(json!({"stateroot/operation-key":"logical-stale"})),
    );
    wait_for_effects(state, 3);
    crash.kill();
    let mut stale_peer = ProxyPeer::spawn(
        config,
        home,
        project,
        &provider,
        &[("FIXTURE_LOOKUP_MODE", "stale")],
    );
    stale_peer.initialize("claude-code");
    stale_peer.list();
    let stale = stale_peer.tool_call(
        422,
        json!({"amount": 7}),
        Some(json!({"stateroot/operation-key":"logical-stale"})),
    );
    assert_eq!(stale["result"]["isError"], true, "{stale}");
    assert_eq!(tool_payload(&stale)["operation_status"], "unresolved");
    assert_eq!(effects(state).len(), 3);
    let record = record_for_request(project, 421);
    assert_eq!(record["status"], "unresolved");
    assert!(record["result"].is_null());
    let attempts = record["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[1]["status"], "unresolved");
    assert_eq!(attempts[1]["reason"], "provider_evidence_intent_mismatch");

    let mut recovered_peer = ProxyPeer::spawn(config, home, project, &provider, &[]);
    recovered_peer.initialize("claude-code");
    recovered_peer.list();
    let recovered = recovered_peer.tool_call(
        423,
        json!({"amount": 7}),
        Some(json!({"stateroot/operation-key":"logical-stale"})),
    );
    assert_ne!(recovered["result"]["isError"], true, "{recovered}");
    assert_eq!(tool_payload(&recovered)["amount"], 7);
    assert_eq!(effects(state).len(), 3);
    let record = record_for_request(project, 421);
    assert_eq!(record["status"], "completed");
    assert_eq!(
        record["attempts"].as_array().unwrap().last().unwrap()["status"],
        "recovered"
    );

    // A provider late reply for an unrelated id is dropped, not forwarded.
    let mut late = ProxyPeer::spawn(
        config,
        home,
        project,
        &provider,
        &[("FIXTURE_LATE_REPLY", "1")],
    );
    late.initialize("claude-code");
    late.list();
    let reply = late.tool_call(
        431,
        json!({"amount": 8}),
        Some(json!({"stateroot/operation-key":"logical-late"})),
    );
    assert_eq!(tool_payload(&reply)["amount"], 8);
    assert!(!tool_payload(&reply).to_string().contains("stale"));
    assert_eq!(effects(state).len(), 4);
}

#[cfg(unix)]
#[test]
fn mcp_proxy_surfaces_unresolved_for_unsupported_or_missing_provider_evidence() {
    if !python3_available() {
        eprintln!("python3 unavailable; skipping operation fixture");
        return;
    }
    let config = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let (config, home, project, state) = (config.path(), home.path(), project.path(), state.path());
    init_project(config, home, project);
    let provider = fixture_provider_command(project, state);

    // Unsupported provider: a normal call still works, but an uncertain send
    // is never blind-retried.
    let mut normal = ProxyPeer::spawn(
        config,
        home,
        project,
        &provider,
        &[("FIXTURE_UNSUPPORTED", "1")],
    );
    normal.initialize("claude-code");
    normal.list();
    let ok = normal.tool_call(
        501,
        json!({"amount": 1}),
        Some(json!({"stateroot/operation-key":"unsupported-normal"})),
    );
    assert_ne!(ok["result"]["isError"], true, "{ok}");
    assert_eq!(effects(state).len(), 1);
    let stored: Value =
        serde_json::from_slice(&std::fs::read(state.join("state.json")).unwrap()).unwrap();
    assert!(
        stored["operations"]
            .as_object()
            .is_none_or(|ops| ops.is_empty()),
        "unsupported provider must not receive private recovery metadata"
    );
    let mut crash = ProxyPeer::spawn(
        config,
        home,
        project,
        &provider,
        &[("FIXTURE_UNSUPPORTED", "1"), ("FIXTURE_DELAY_MS", "1200")],
    );
    crash.initialize("claude-code");
    crash.list();
    crash.send_tool_call(
        502,
        json!({"amount": 2}),
        Some(json!({"stateroot/operation-key":"unsupported-crash"})),
    );
    wait_for_effects(state, 2);
    crash.kill();
    let mut retry = ProxyPeer::spawn(
        config,
        home,
        project,
        &provider,
        &[("FIXTURE_UNSUPPORTED", "1")],
    );
    retry.initialize("claude-code");
    retry.list();
    let unresolved = retry.tool_call(
        503,
        json!({"amount": 2}),
        Some(json!({"stateroot/operation-key":"unsupported-crash"})),
    );
    assert_eq!(unresolved["result"]["isError"], true, "{unresolved}");
    let payload = tool_payload(&unresolved);
    assert_eq!(payload["operation_status"], "unresolved");
    assert_eq!(payload["attempt_sent"], false);
    assert_eq!(
        effects(state).len(),
        2,
        "unsupported provider was not retried"
    );
    let record = record_for_request(project, 502);
    assert_eq!(record["status"], "unresolved");
    let attempts = record["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0]["status"], "sent");
    assert_eq!(attempts[1]["status"], "unresolved");
    assert_eq!(attempts[1]["evidence"], "provider_evidence_unsupported");
    assert_eq!(attempts[1]["reason"], "provider_evidence_unsupported");

    // Missing or ambiguous provider evidence also refuses a blind retry, while
    // a later valid lookup recovers the original result.
    let mut missing_crash = ProxyPeer::spawn(
        config,
        home,
        project,
        &provider,
        &[("FIXTURE_DELAY_MS", "1200")],
    );
    missing_crash.initialize("claude-code");
    missing_crash.list();
    missing_crash.send_tool_call(
        511,
        json!({"amount": 3}),
        Some(json!({"stateroot/operation-key":"missing-evidence"})),
    );
    wait_for_effects(state, 3);
    missing_crash.kill();
    for (request_id, mode) in [
        (512, "malformed"),
        (513, "unproven"),
        (515, "silent"),
        (516, "echo"),
        (517, "forged_unsent"),
        (518, "forged_found"),
        (519, "echo_ref"),
    ] {
        let mut missing = ProxyPeer::spawn(
            config,
            home,
            project,
            &provider,
            &[
                ("FIXTURE_LOOKUP_MODE", mode),
                ("STATEROOT_TEST_OPERATION_LOOKUP_TIMEOUT_MS", "150"),
            ],
        );
        missing.initialize("claude-code");
        missing.list();
        let reply = missing.tool_call(
            request_id,
            json!({"amount": 3}),
            Some(json!({"stateroot/operation-key":"missing-evidence"})),
        );
        assert_eq!(reply["result"]["isError"], true, "{reply}");
        assert_eq!(tool_payload(&reply)["operation_status"], "unresolved");
        assert_eq!(effects(state).len(), 3);
    }
    let mut recovered = ProxyPeer::spawn(config, home, project, &provider, &[]);
    recovered.initialize("claude-code");
    recovered.list();
    let reply = recovered.tool_call(
        514,
        json!({"amount": 3}),
        Some(json!({"stateroot/operation-key":"missing-evidence"})),
    );
    assert_ne!(reply["result"]["isError"], true, "{reply}");
    assert_eq!(tool_payload(&reply)["amount"], 3);
    assert_eq!(effects(state).len(), 3);
    let record = record_for_request(project, 511);
    assert_eq!(record["status"], "completed");
    let attempts = record["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 9);
    assert_eq!(attempts[1]["status"], "unresolved");
    assert_eq!(attempts[1]["reason"], "provider_evidence_malformed");
    assert_eq!(attempts[2]["status"], "unresolved");
    assert_eq!(
        attempts[2]["reason"],
        "provider_evidence_does_not_prove_unsent"
    );
    assert_eq!(attempts[3]["status"], "unresolved");
    assert_eq!(attempts[3]["reason"], "provider_lookup_timed_out");
    assert_eq!(attempts[4]["reason"], "provider_evidence_malformed");
    assert_eq!(attempts[5]["reason"], "provider_evidence_attempt_mismatch");
    assert_eq!(attempts[6]["reason"], "provider_evidence_missing_reference");
    assert_eq!(attempts[7]["reason"], "provider_evidence_echoed_reference");
    assert_eq!(attempts[8]["status"], "recovered");

    // Interruption after the durable sending marker but before the provider
    // write: provider evidence proves the send never happened, so retry is
    // allowed and effects once.
    let mut marker = ProxyPeer::spawn(
        config,
        home,
        project,
        &provider,
        &[("STATEROOT_TEST_OPERATION_INTERRUPT", "after-send-marker")],
    );
    marker.initialize("claude-code");
    marker.list();
    marker.send_tool_call(
        521,
        json!({"amount": 4}),
        Some(json!({"stateroot/operation-key":"proven-unsent"})),
    );
    assert_eq!(marker.wait_exit(), 86);
    assert_eq!(effects(state).len(), 3);
    let record = record_for_request(project, 521);
    assert_eq!(record["status"], "sending");
    let mut retried = ProxyPeer::spawn(config, home, project, &provider, &[]);
    retried.initialize("claude-code");
    retried.list();
    let retried_reply = retried.tool_call(
        522,
        json!({"amount": 4}),
        Some(json!({"stateroot/operation-key":"proven-unsent"})),
    );
    assert_ne!(retried_reply["result"]["isError"], true, "{retried_reply}");
    assert_eq!(tool_payload(&retried_reply)["amount"], 4);
    assert_eq!(effects(state).len(), 4);
    let record = record_for_request(project, 521);
    assert_eq!(record["status"], "completed");
    let attempts = record["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0]["status"], "sending");
    assert_eq!(attempts[0]["evidence"], "provider_negative_unsent");
    assert_eq!(
        attempts[0]["provider_reference"],
        format!(
            "fixture-store:negatives/{}",
            attempts[0]["id"].as_str().unwrap()
        )
    );
    assert_eq!(attempts[0]["negative_proof"]["outcome"], "unsent");
    assert_eq!(attempts[0]["negative_proof"]["attempt"], attempts[0]["id"]);
    assert_eq!(attempts[1]["status"], "acknowledged");
    assert!(lookup_events(state)
        .iter()
        .any(|line| line.contains("\tunsent")));
    let stored: Value =
        serde_json::from_slice(&std::fs::read(state.join("state.json")).unwrap()).unwrap();
    let original_attempt = attempts[0]["id"].as_str().unwrap();
    assert_eq!(
        stored["negatives"][original_attempt]["reference"],
        attempts[0]["provider_reference"]
    );

    // After an effect exists, a missing or damaged provider store cannot prove
    // the send unsent and must not create a second effect.
    let mut lost = ProxyPeer::spawn(
        config,
        home,
        project,
        &provider,
        &[("FIXTURE_DELAY_MS", "1200")],
    );
    lost.initialize("claude-code");
    lost.list();
    lost.send_tool_call(
        531,
        json!({"amount": 5}),
        Some(json!({"stateroot/operation-key":"lost-store"})),
    );
    wait_for_effects(state, 5);
    lost.kill();
    let hidden = state.join("state.hidden");
    std::fs::rename(state.join("state.json"), &hidden).unwrap();
    let mut missing_store = ProxyPeer::spawn(config, home, project, &provider, &[]);
    missing_store.initialize("claude-code");
    missing_store.list();
    let unresolved = missing_store.tool_call(
        532,
        json!({"amount": 5}),
        Some(json!({"stateroot/operation-key":"lost-store"})),
    );
    assert_eq!(unresolved["result"]["isError"], true, "{unresolved}");
    assert_eq!(tool_payload(&unresolved)["operation_status"], "unresolved");
    assert_eq!(effects(state).len(), 5);
    std::fs::rename(&hidden, state.join("state.json")).unwrap();
    std::fs::write(state.join("state.json"), b"{not-json").unwrap();
    let mut damaged = ProxyPeer::spawn(config, home, project, &provider, &[]);
    damaged.initialize("claude-code");
    damaged.list();
    let unresolved = damaged.tool_call(
        533,
        json!({"amount": 5}),
        Some(json!({"stateroot/operation-key":"lost-store"})),
    );
    assert_eq!(unresolved["result"]["isError"], true, "{unresolved}");
    assert_eq!(tool_payload(&unresolved)["operation_status"], "unresolved");
    assert_eq!(effects(state).len(), 5);
}

#[cfg(unix)]
#[test]
fn mcp_proxy_legacy_project_passthrough_and_unknown_record_preservation() {
    if !python3_available() {
        eprintln!("python3 unavailable; skipping operation fixture");
        return;
    }
    let config = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let plain = tempfile::tempdir().unwrap();
    let plain_state = tempfile::tempdir().unwrap();
    let (config, home) = (config.path(), home.path());

    // Outside a StateRoot project the proxy is a transparent adapter and
    // creates no project state.
    let provider = fixture_provider_command(plain.path(), plain_state.path());
    let mut legacy_pass = ProxyPeer::spawn(config, home, plain.path(), &provider, &[]);
    legacy_pass.initialize("claude-code");
    legacy_pass.list();
    let reply = legacy_pass.tool_call(601, json!({"amount": 42}), None);
    assert_ne!(reply["result"]["isError"], true, "{reply}");
    assert_eq!(effects(plain_state.path()).len(), 1);
    assert!(!plain.path().join(".stateroot").exists());

    // A legacy manifest without operation state still records portable
    // evidence without rewriting existing project files.
    let project = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let root = project.path().join(".stateroot");
    std::fs::create_dir_all(&root).unwrap();
    let manifest = json!({
        "schema_version":"stateroot.manifest.v1",
        "project_id":"legacy-project",
        "name":"Legacy"
    });
    let manifest_path = root.join("manifest.json");
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).unwrap();
    std::fs::write(&manifest_path, &manifest_bytes).unwrap();
    let provider = fixture_provider_command(project.path(), state.path());
    let mut peer = ProxyPeer::spawn(config, home, project.path(), &provider, &[]);
    peer.initialize("claude-code");
    peer.list();
    let ordinary = peer.tool_call(611, json!({"amount": 43}), None);
    assert_ne!(ordinary["result"]["isError"], true, "{ordinary}");
    assert_eq!(effects(state.path()).len(), 1);
    assert!(operation_records(project.path()).is_empty());
    let reply = peer.tool_call(613, json!({"amount": 43}), op_key("legacy-explicit"));
    assert_ne!(reply["result"]["isError"], true, "{reply}");
    assert_eq!(effects(state.path()).len(), 2);
    assert_eq!(std::fs::read(&manifest_path).unwrap(), manifest_bytes);
    let record = record_for_request(project.path(), 613);
    assert_eq!(record["identity"]["project_id"], "legacy-project");
    assert!(record["identity"]["server"] == "sim" && record["identity"]["tool"] == "deposit");

    // Unknown future fields and statuses are preserved byte-for-byte and never
    // guessed into a send or a successful result.
    use sha2::Digest as _;
    let args = json!({"amount": 77});
    let intent = format!(
        "{:x}",
        sha2::Sha256::digest(
            serde_json::to_vec(&json!({"server":"sim","tool":"deposit","arguments":args})).unwrap()
        )
    );
    let key = format!(
        "op_{}",
        &format!("{:x}", sha2::Sha256::digest(b"explicit\0future-key"))[..32]
    );
    let operation_dir = root.join("local/operations");
    std::fs::create_dir_all(&operation_dir).unwrap();
    let record_path = operation_dir.join(format!("{key}.json"));
    let future_record = json!({
        "schema_version":"stateroot.operation.v1",
        "key": key,
        "intent_sha256": intent,
        "status": "future_status",
        "identity": {"server":"sim","tool":"deposit","unknown":"preserved"},
        "attempts": [],
        "result": null,
        "unknown_field": {"preserved": true}
    });
    let future_bytes = serde_json::to_vec_pretty(&future_record).unwrap();
    std::fs::write(&record_path, &future_bytes).unwrap();
    let reply = peer.tool_call(
        612,
        args,
        Some(json!({"stateroot/operation-key":"future-key"})),
    );
    assert_eq!(reply["result"]["isError"], true, "{reply}");
    assert_eq!(tool_payload(&reply)["operation_status"], "unresolved");
    assert_eq!(effects(state.path()).len(), 2);
    assert_eq!(std::fs::read(&record_path).unwrap(), future_bytes);
    assert_eq!(
        serde_json::from_slice::<Value>(&future_bytes).unwrap()["unknown_field"]["preserved"],
        true
    );
}

#[cfg(unix)]
#[test]
fn mcp_proxy_operation_storage_and_steady_state_overhead_are_bounded() {
    if !python3_available() {
        eprintln!("python3 unavailable; skipping operation fixture");
        return;
    }
    let config = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let plain = tempfile::tempdir().unwrap();
    let plain_state = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let (config, home) = (config.path(), home.path());
    init_project(config, home, project.path());

    // Baseline: the same proxy and provider without project-local operation
    // instrumentation.
    let baseline_provider = fixture_provider_command(plain.path(), plain_state.path());
    let mut baseline = ProxyPeer::spawn(config, home, plain.path(), &baseline_provider, &[]);
    baseline.initialize("claude-code");
    baseline.list();
    let started = std::time::Instant::now();
    for amount in 1..=20 {
        let reply = baseline.tool_call(700 + amount, json!({"amount": amount}), None);
        assert_ne!(reply["result"]["isError"], true, "{reply}");
    }
    let baseline_ms = started.elapsed().as_secs_f64() * 1000.0 / 20.0;

    // Ordinary project calls stay transparent and write no operation records.
    let provider = fixture_provider_command(project.path(), state.path());
    let mut ordinary = ProxyPeer::spawn(config, home, project.path(), &provider, &[]);
    ordinary.initialize("claude-code");
    ordinary.list();
    let started = std::time::Instant::now();
    for amount in 1..=20 {
        let reply = ordinary.tool_call(800 + amount, json!({"amount": amount}), None);
        assert_ne!(reply["result"]["isError"], true, "{reply}");
    }
    let ordinary_ms = started.elapsed().as_secs_f64() * 1000.0 / 20.0;
    assert!(operation_records(project.path()).is_empty());

    // Instrumented: explicit logical keys inside a StateRoot project.
    let mut peer = ProxyPeer::spawn(config, home, project.path(), &provider, &[]);
    peer.initialize("claude-code");
    peer.list();
    let started = std::time::Instant::now();
    for amount in 1..=20 {
        let reply = peer.tool_call(
            900 + amount,
            json!({"amount": amount}),
            op_key(&format!("overhead-{amount}")),
        );
        assert_ne!(reply["result"]["isError"], true, "{reply}");
    }
    let instrumented_ms = started.elapsed().as_secs_f64() * 1000.0 / 20.0;
    let records = operation_records(project.path());
    assert_eq!(records.len(), 20);
    let storage_bytes = directory_bytes(&project.path().join(".stateroot/local/operations"));
    let bytes_per_operation = storage_bytes / 20;
    assert!(
        bytes_per_operation > 0 && bytes_per_operation < 16 * 1024,
        "{bytes_per_operation}"
    );
    eprintln!(
        "operation evidence metrics: bytes_per_operation={bytes_per_operation} baseline_ms={baseline_ms:.3} ordinary_ms={ordinary_ms:.3} instrumented_ms={instrumented_ms:.3} added_ms={:.3}",
        instrumented_ms - baseline_ms
    );
    assert!(
        instrumented_ms < 2000.0,
        "unexpected steady-state overhead: {instrumented_ms}ms"
    );
}

#[cfg(unix)]
#[test]
fn mcp_proxy_operation_evidence_maps_worker_plan_and_native_session() {
    if !python3_available() {
        eprintln!("python3 unavailable; skipping operation fixture");
        return;
    }
    let config = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let (config, home, project, state) = (config.path(), home.path(), project.path(), state.path());
    init_project(config, home, project);
    use sha2::Digest as _;
    let plan =
        stateroot_core::plans::record(project, "worker plan", "codex", None, "# Worker plan\n")
            .unwrap();
    let plan_digest = format!("{:x}", sha2::Sha256::digest(b"# Worker plan\n"));
    let launch = "8b69e8dd-af53-4a38-8efd-087543660781";
    let delegations = project.join(".stateroot/delegations");
    std::fs::create_dir_all(&delegations).unwrap();
    let record = json!({
        "schema_version":"stateroot.delegation.v2",
        "id":"worker-logical",
        "worker_launch":launch,
        "attempt":2,
        "plan_id":plan.id,
        "plan_revision":3,
        "fork_id":null,
        "harness":"claude",
        "task":"fixture"
    });
    std::fs::write(
        delegations.join("worker-logical.json"),
        serde_json::to_vec_pretty(&record).unwrap(),
    )
    .unwrap();
    let mailbox = stateroot_core::peers::Mailbox::open(project).unwrap();
    let worker_path = mailbox.worker_path(uuid::Uuid::parse_str(launch).unwrap());
    std::fs::create_dir_all(worker_path.parent().unwrap()).unwrap();
    std::fs::write(
        &worker_path,
        serde_json::to_vec(&json!("native-session-address")).unwrap(),
    )
    .unwrap();
    let launch_env =
        serde_json::to_string(&json!([launch, "claude", project.to_string_lossy()])).unwrap();
    let provider = fixture_provider_command(project, state);
    let mut peer = ProxyPeer::spawn(
        config,
        home,
        project,
        &provider,
        &[("STATEROOT_WORKER_LAUNCH", launch_env.as_str())],
    );
    peer.initialize("claude-code");
    peer.list();
    let reply = peer.tool_call(901, json!({"amount": 9}), op_key("worker-legacy-revision"));
    assert_ne!(reply["result"]["isError"], true, "{reply}");
    let record = record_for_request(project, 901);
    let identity = &record["identity"];
    assert_eq!(identity["worker"]["worker_launch"], launch);
    assert_eq!(identity["worker"]["delegation_id"], "worker-logical");
    assert_eq!(identity["worker"]["delegation_attempt"], 2);
    assert_eq!(identity["native_session"], "native-session-address");
    assert_eq!(identity["plan_id"], plan.id);
    assert_eq!(identity["plan_revision"], 3);
    assert_eq!(identity["plan_digest"], plan_digest);
    assert_eq!(
        identity["worker"]["native_session"],
        "native-session-address"
    );
    assert!(identity["verification"].is_null());

    let revision = format!("{:x}", sha2::Sha256::digest(b"plan-readiness"));
    let intended_root = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let launch = "9c70f9ee-bf64-5b49-9ffe-198654771892";
    let record = json!({
        "schema_version":"stateroot.delegation.v2",
        "id":"worker-logical-string",
        "worker_launch":launch,
        "attempt":3,
        "plan_id":plan.id,
        "plan_revision": revision,
        "plan_digest": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        "intended_root": intended_root,
        "fork_id":null,
        "harness":"claude",
        "task":"fixture"
    });
    std::fs::write(
        delegations.join("worker-logical-string.json"),
        serde_json::to_vec_pretty(&record).unwrap(),
    )
    .unwrap();
    let worker_path = mailbox.worker_path(uuid::Uuid::parse_str(launch).unwrap());
    std::fs::write(
        &worker_path,
        serde_json::to_vec(&json!("native-session-address")).unwrap(),
    )
    .unwrap();
    let launch_env =
        serde_json::to_string(&json!([launch, "claude", project.to_string_lossy()])).unwrap();
    let mut pinned = ProxyPeer::spawn(
        config,
        home,
        project,
        &provider,
        &[("STATEROOT_WORKER_LAUNCH", launch_env.as_str())],
    );
    pinned.initialize("claude-code");
    pinned.list();
    let reply = pinned.tool_call(902, json!({"amount": 10}), op_key("worker-string-revision"));
    assert_ne!(reply["result"]["isError"], true, "{reply}");
    let record = record_for_request(project, 902);
    let identity = &record["identity"];
    assert_eq!(identity["plan_revision"], revision);
    assert_eq!(
        identity["plan_digest"],
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
    );
    assert_eq!(identity["intended_root"], intended_root);
    assert_eq!(identity["live_plan_digest"], plan_digest);
    assert_eq!(identity["plan_digest_drift"], true);
    assert_ne!(identity["plan_digest"], identity["live_plan_digest"]);
}
