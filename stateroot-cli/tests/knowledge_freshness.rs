//! L4 knowledge provenance + freshness workflow regression.
//!
//! One real-CLI journey over the five acceptance boundaries:
//! - an interrupted decision captured through the durable v2 observation store
//!   is distilled, recalled during an index outage with a resolvable source,
//!   and its authored wiki note disappears when the source is removed;
//! - a superseded learning is never presented as current: the old query
//!   resolves to the superseding choice with explicit provenance;
//! - a tombstoned canonical session is not resurrected by recall even though
//!   its native transcript stays on disk;
//! - an edit or deletion of the live observation segment while agentic
//!   synthesis is running rejects the stale candidate, keeps the prior page,
//!   and a missing declared dependency is shown as unavailable provenance.

#[path = "support/mod.rs"]
mod support;

use std::path::Path;

use serde_json::{json, Value};
use support::{homes, init_project, stateroot};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn hook(
    config_home: &Path,
    user_home: &Path,
    project: &Path,
    harness: &str,
    event: &str,
    payload: Value,
) -> assert_cmd::assert::Assert {
    stateroot(config_home, user_home, project)
        .args(["hook", event, "--harness", harness])
        .write_stdin(payload.to_string())
        .assert()
}

fn stdout_of(out: assert_cmd::assert::Assert) -> String {
    String::from_utf8(out.get_output().stdout.clone()).expect("utf8 stdout")
}

fn mark_superseded(project: &Path, old_id: &str, successor_id: &str) {
    let path = project.join(".stateroot/learnings/general.md");
    let text = std::fs::read_to_string(&path).expect("learning store");
    let mut found = false;
    let updated: String = text
        .lines()
        .map(|line| {
            if line.contains(&format!("id: {old_id};")) {
                found = true;
                line.replace(" -->", &format!("; superseded_by: {successor_id} -->"))
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(found, "old learning line present: {text}");
    std::fs::write(&path, format!("{updated}\n")).expect("write learning store");
}

#[test]
fn interrupted_decision_supersession_tombstone_and_missing_source_are_legible() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    // --- real interrupted decision captured in the durable v2 segment store --.
    let decision = "AmberDecision keep the service on port 8080 and restart via systemd.";
    hook(
        config_home.path(),
        user_home.path(),
        project.path(),
        "codex",
        "user_prompt_submit",
        json!({"session_id": "s-decision", "prompt": decision}),
    )
    .success();
    let segment = project
        .path()
        .join(".stateroot/spool/segments/codex__s-decision.jsonl");
    assert!(segment.is_file(), "v2 capture segment exists: {segment:?}");

    // Deterministic distill and the optional compiler identity read the live
    // durable store, not only the legacy observations.jsonl spool.
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["learnings", "distill"])
        .assert()
        .success();
    assert!(
        stdout_of(out).contains("inbox"),
        "distill reports inbox ingest"
    );
    let inbox = std::fs::read_to_string(project.path().join(".stateroot/wiki/pages/_inbox.md"))
        .expect("inbox");
    assert!(
        inbox.contains("AmberDecision keep the service"),
        "v2 observation decision distilled into inbox: {inbox}"
    );

    // An authored wiki note from harness memory is also current knowledge.
    let memories = user_home.path().join(".codex/memories");
    std::fs::create_dir_all(&memories).expect("codex memories");
    std::fs::write(
        memories.join("decision-note.md"),
        "AmberDecision source note: deployment runbook is current.\n",
    )
    .expect("note");
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["memory", "sync", "--harness", "codex"])
        .assert()
        .success();
    let page_rel = "wiki/pages/harness/codex/decision-note.md";
    let page_path = project.path().join(".stateroot").join(page_rel);
    assert!(page_path.is_file(), "imported page exists: {page_path:?}");

    // Index outage: raw durable evidence AND current authored wiki pages stay
    // retrievable, explicitly labeled stale, with exact source locators.
    let db = stateroot_core::memory_index::index_path(project.path());
    let _ = std::fs::remove_file(&db);
    std::fs::create_dir_all(&db).expect("unavailable index lane");
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["memory", "recall", "AmberDecision", "--limit", "8"])
        .assert()
        .success();
    let recall = stdout_of(out);
    assert!(
        recall.contains("(raw observation)") && recall.contains("AmberDecision keep the service"),
        "raw decision survives index outage: {recall}"
    );
    let cap = recall
        .split_whitespace()
        .find(|token| token.starts_with("cap_"))
        .map(|token| token.trim_end_matches(['|', ']']))
        .expect("raw capture locator");
    let shown = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["observations", "show", cap])
        .assert()
        .success();
    let shown = stdout_of(shown);
    assert!(
        shown.contains(decision) && shown.contains("s-decision"),
        "raw locator resolves exact source: {shown}"
    );
    assert!(
        recall.contains(&format!("[page | {page_rel}"))
            && recall.contains("[stale]")
            && recall.contains("freshness: stale"),
        "wiki page stays retrievable with honest stale freshness: {recall}"
    );

    // Removing the authored source removes it from the stale fallback too —
    // stale generations never resurrect deleted current knowledge.
    std::fs::remove_file(&page_path).expect("delete authored page");
    let db = stateroot_core::memory_index::index_path(project.path());
    let _ = std::fs::remove_file(&db);
    let _ = std::fs::create_dir_all(&db);
    let output = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["memory", "recall", "AmberDecision", "--limit", "8"])
        .output()
        .expect("recall after source deletion");
    assert!(
        output.status.success(),
        "raw observation still answers: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let recall = String::from_utf8(output.stdout).expect("utf8");
    assert!(
        !recall.contains(page_rel),
        "deleted wiki source is not returned as current: {recall}"
    );

    // --- supersession: old query resolves to the current authored choice ----.
    let old_id = stdout_of(
        stateroot(config_home.path(), user_home.path(), project.path())
            .args(["learn", "record", "CobaltOld bind legacy 8080"])
            .assert()
            .success(),
    )
    .split_whitespace()
    .find(|word| word.starts_with("lrn_"))
    .expect("old learning id")
    .to_string();
    let new_id = stdout_of(
        stateroot(config_home.path(), user_home.path(), project.path())
            .args(["learn", "record", "CobaltNew bind current 9090"])
            .assert()
            .success(),
    )
    .split_whitespace()
    .find(|word| word.starts_with("lrn_"))
    .expect("new learning id")
    .to_string();
    mark_superseded(project.path(), &old_id, &new_id);

    let listed = stdout_of(
        stateroot(config_home.path(), user_home.path(), project.path())
            .args(["learnings", "list", "--status", "active"])
            .assert()
            .success(),
    );
    assert!(
        listed.contains(&format!("superseded_by {new_id}")),
        "superseded learning is labeled in list output: {listed}"
    );
    let recalled = stdout_of(
        stateroot(config_home.path(), user_home.path(), project.path())
            .args(["memory", "recall", "CobaltOld"])
            .assert()
            .success(),
    );
    assert!(
        recalled.contains(&format!("project:{new_id}"))
            && recalled.contains("CobaltNew bind current 9090")
            && recalled.contains(&format!("supersedes {old_id}: CobaltOld bind legacy 8080")),
        "query for old instruction surfaces the superseding choice with provenance: {recalled}"
    );
    assert!(
        !recalled.contains(&format!("project:{old_id}")),
        "superseded instruction is not returned as current: {recalled}"
    );

    // The digest carries the current choice and never the superseded one.
    std::fs::write(
        project.path().join("handoff-input.json"),
        r#"{"objective":"Continue the service bind","task":"Continue implementation","context_summary":"Project evidence captured.","next_actions":["Continue from the captured state"],"failures":[]}"#,
    )
    .expect("handoff input");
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
            "Continue the service bind",
        ])
        .assert()
        .success();
    let digest = stdout_of(
        stateroot(config_home.path(), user_home.path(), project.path())
            .args(["resume", "--harness", "codex"])
            .assert()
            .success(),
    );
    assert!(
        digest.contains("CobaltNew bind current 9090"),
        "current choice is in the resumed context: {digest}"
    );
    assert!(
        !digest.contains("CobaltOld bind legacy 8080"),
        "superseded choice is not presented as current preference: {digest}"
    );

    // --- tombstone: purged canonical session cannot return via native source -.
    let db = stateroot_core::memory_index::index_path(project.path());
    let _ = std::fs::remove_dir_all(&db);
    let _ = std::fs::remove_file(&db);
    let codex_dir = user_home.path().join(".codex/sessions/test");
    std::fs::create_dir_all(&codex_dir).expect("codex sessions");
    let events = [
        json!({"type":"session_meta","payload":{"id":"tomb-1","cwd":project.path(),"timestamp":"2026-10-08T00:00:00Z"}}),
        json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"TombstoneCanary binding decision"}]}}),
    ];
    std::fs::write(
        codex_dir.join("rollout-tomb-1.jsonl"),
        events
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n",
    )
    .expect("rollout write");
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["session", "sync", "--harness", "codex"])
        .assert()
        .success();
    let before = stdout_of(
        stateroot(config_home.path(), user_home.path(), project.path())
            .args(["memory", "recall", "TombstoneCanary"])
            .assert()
            .success(),
    );
    assert!(
        before.contains("TombstoneCanary binding decision"),
        "native session evidence indexed before purge: {before}"
    );
    let purge = stdout_of(
        stateroot(config_home.path(), user_home.path(), project.path())
            .args(["session", "purge", "tomb-1", "--yes"])
            .assert()
            .success(),
    );
    assert!(purge.contains("purged: 1"), "purge output: {purge}");
    let tombstones = std::fs::read_to_string(project.path().join(".stateroot/tombstones.jsonl"))
        .expect("tombstones");
    assert!(
        tombstones.contains("codex:tomb-1"),
        "shared tombstone recorded: {tombstones}"
    );
    // Native retains its bytes, yet recall rebuilds under the tombstone.
    assert!(codex_dir.join("rollout-tomb-1.jsonl").is_file());
    let after = stdout_of(
        stateroot(config_home.path(), user_home.path(), project.path())
            .args(["memory", "recall", "TombstoneCanary"])
            .assert()
            .success(),
    );
    assert!(
        !after.contains("TombstoneCanary binding decision"),
        "tombstoned session is never resurrected by recall: {after}"
    );
}

struct SynthFixture {
    config: tempfile::TempDir,
    home: tempfile::TempDir,
    project: tempfile::TempDir,
}

impl SynthFixture {
    fn new() -> Self {
        let fixture = Self {
            config: tempfile::tempdir().unwrap(),
            home: tempfile::tempdir().unwrap(),
            project: tempfile::tempdir().unwrap(),
        };
        init_project(
            fixture.config.path(),
            fixture.home.path(),
            fixture.project.path(),
        );
        fixture
    }

    fn compile(&self, provider: &str, args: &[&str]) -> String {
        let mut command = stateroot(self.config.path(), self.home.path(), self.project.path());
        command
            .args(["wiki", "compile"])
            .args(args)
            .env("PATH", "")
            .env("DEEPSEEK_API_KEY", "fixture-only")
            .env("STATEROOT_SYNTHESIS_API_BASE", provider);
        for name in [
            "OPENCLAW_BUNDLED_SKILLS_DIR",
            "OPENCLAW_STATE_DIR",
            "OPENCLAW_CONFIG_PATH",
            "NVM_SYMLINK",
            "NVM_HOME",
            "APPDATA",
            "LOCALAPPDATA",
        ] {
            command.env_remove(name);
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    fn governance(&self) -> Value {
        serde_json::from_slice(
            &std::fs::read(self.project.path().join(".stateroot/ingest-gov.json")).unwrap(),
        )
        .unwrap()
    }

    fn page(&self) -> String {
        std::fs::read_to_string(
            self.project
                .path()
                .join(".stateroot/wiki/pages/deployment.md"),
        )
        .expect("deployment page")
    }
}

fn ingest_response(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({"choices": [{"message": {"content": json!({
        "pages": [{"slug": "deployment", "body": body, "summary": "deployment", "kind": "concept"}],
        "memory_facts": []
    }).to_string()}}]}))
}

#[tokio::test]
async fn synthesis_rejects_edited_deleted_source_and_shows_missing_dependency() {
    let fixture = SynthFixture::new();
    let project = fixture.project.path();
    std::fs::write(project.join("source.txt"), "Deployment version one").unwrap();
    hook(
        fixture.config.path(),
        fixture.home.path(),
        project,
        "codex",
        "user_prompt_submit",
        json!({
            "session_id": "s-synth",
            "prompt": "SynthesisSeed keep the deployment on port 8080"
        }),
    )
    .success();
    let segment = project.join(".stateroot/spool/segments/codex__s-synth.jsonl");
    assert!(segment.is_file(), "synthesis source segment: {segment:?}");

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ingest_response("Deployment is observed from source"))
        .mount(&server)
        .await;
    let refs =
        r#"[{"kind":"source","path":"source.txt"},{"kind":"source","path":"attachment.txt"}]"#;
    let outcome = fixture.compile(&server.uri(), &["--dependencies", refs]);
    assert!(outcome.contains("agentic ingest"), "{outcome}");
    let request: Value = serde_json::from_slice(
        &server
            .received_requests()
            .await
            .unwrap()
            .last()
            .unwrap()
            .body,
    )
    .unwrap();
    let payload = request["messages"][1]["content"].as_str().unwrap();
    let payload: Value = serde_json::from_str(payload).unwrap();
    let deps = payload["dependencies"].as_array().expect("resolved deps");
    let source = deps
        .iter()
        .find(|dep| dep["reference"]["path"] == "source.txt")
        .expect("source dep");
    assert_eq!(source["availability"], "available");
    assert!(source["content"].as_str().unwrap().contains("version one"));
    let missing = deps
        .iter()
        .find(|dep| dep["reference"]["path"] == "attachment.txt")
        .expect("missing dep");
    assert_eq!(missing["availability"], "unavailable");
    assert!(missing["content"].is_null());
    assert!(missing["detail"]
        .as_str()
        .unwrap()
        .contains("attachment.txt"));

    let page = fixture.page();
    assert!(page.contains("Deployment is observed from source"));
    assert!(page.contains("sources:"), "provenance frontmatter: {page}");
    assert!(
        page.contains("source:source.txt [available; sha256:"),
        "{page}"
    );
    assert!(
        page.contains("source:attachment.txt [unavailable;"),
        "missing dependency is visible on the synthesized page: {page}"
    );
    let applied = fixture.governance();
    assert_eq!(applied["optional_status"], "applied", "{applied}");
    assert_eq!(
        applied["last_success"]["label"],
        "synthesized; application observed, semantic correctness unverified"
    );
    let success_sha = applied["optional_success_sha256"].clone();
    let page_before = page;

    // Edit the durable v2 observation segment while generation is in flight.
    server.reset().await;
    let edited_segment = segment.clone();
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(move |_: &wiremock::Request| {
            let text = std::fs::read_to_string(&edited_segment).unwrap();
            std::fs::write(&edited_segment, text.replace("port 8080", "port 9090")).unwrap();
            ingest_response("Stale edit answer")
        })
        .mount(&server)
        .await;
    let outcome = fixture.compile(&server.uri(), &["--force"]);
    assert!(
        outcome.contains("stale") && outcome.contains("source changed during generation"),
        "edited observation segment rejects stale synthesis: {outcome}"
    );
    assert_eq!(
        fixture.page(),
        page_before,
        "authored/current page retained"
    );
    let stale = fixture.governance();
    assert_eq!(stale["optional_status"], "stale", "{stale}");
    assert_eq!(stale["optional_success_sha256"], success_sha);
    assert_eq!(
        stale["optional_detail"], "source changed during generation",
        "{stale}"
    );

    // Delete the segment while synthesis is in flight: same rejection.
    server.reset().await;
    let deleted_segment = segment.clone();
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(move |_: &wiremock::Request| {
            std::fs::remove_file(&deleted_segment).unwrap();
            ingest_response("Stale delete answer")
        })
        .mount(&server)
        .await;
    let outcome = fixture.compile(&server.uri(), &["--force"]);
    assert!(
        outcome.contains("stale") && outcome.contains("source changed during generation"),
        "deleted observation segment rejects stale synthesis: {outcome}"
    );
    assert!(
        !segment.exists(),
        "fixture deletion happened during synthesis"
    );
    assert_eq!(fixture.page(), page_before, "page still not overwritten");
    let stale = fixture.governance();
    assert_eq!(stale["optional_status"], "stale", "{stale}");
    assert_eq!(stale["optional_success_sha256"], success_sha);

    // A stable source change now succeeds and records the refreshed provenance.
    server.reset().await;
    std::fs::write(project.join("source.txt"), "Deployment version three").unwrap();
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ingest_response("Current deployment synthesized"))
        .mount(&server)
        .await;
    let outcome = fixture.compile(&server.uri(), &[]);
    assert!(outcome.contains("agentic ingest"), "{outcome}");
    let current = fixture.page();
    assert!(
        current.contains("Current deployment synthesized"),
        "{current}"
    );
    assert!(
        current.contains("source:attachment.txt [unavailable;"),
        "{current}"
    );
    assert_ne!(
        fixture.governance()["optional_success_sha256"],
        success_sha,
        "current successful generation has a new identity"
    );

    // With the derived index unavailable, recall still finds the current
    // synthesized page with explicit stale freshness and source path.
    let db = stateroot_core::memory_index::index_path(project);
    let _ = std::fs::remove_file(&db);
    std::fs::create_dir_all(&db).unwrap();
    let out = stateroot(fixture.config.path(), fixture.home.path(), project)
        .args(["memory", "recall", "Current deployment synthesized"])
        .assert()
        .success();
    let recall = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(stderr.contains("Unavailable"), "{stderr}");
    assert!(
        recall.contains("[page | wiki/pages/deployment.md")
            && recall.contains("[stale]")
            && recall.contains("freshness: stale")
            && recall.contains("Current deployment synthesized"),
        "current wiki page survives unavailable index: {recall}"
    );
    assert!(
        recall.contains("attachment.txt [unavailable;"),
        "recall exposes missing-dependency provenance: {recall}"
    );
}
