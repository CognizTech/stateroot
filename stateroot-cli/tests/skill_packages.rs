//! Progressive Skill package authoring/discovery/read contract through the CLI.
#[path = "support/mod.rs"]
mod support;

use serde_json::{json, Value};
use support::homes;

fn stateroot(
    config: &std::path::Path,
    home: &std::path::Path,
    project: &std::path::Path,
) -> assert_cmd::Command {
    let mut command = support::stateroot(config, home, project);
    command.env("PATH", "");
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
    command
}

#[test]
fn chinese_skill_crossing_scan_boundary_keeps_resume_and_status_usable() {
    let (config, home) = homes();
    let project = tempfile::tempdir().unwrap();
    let cli = || {
        let mut command = stateroot(config.path(), home.path(), project.path());
        command.env_remove("CODEBUDDY_CONFIG_DIR");
        command
    };
    cli().arg("init").assert().success();
    let header = "---\nname: unicode-boundary\ndescription: \"";
    let description = format!("{}给🧞完整技能说明", "a".repeat(398 - header.len()));
    let body = format!("{header}{description}\"\n---\n# Unicode boundary\n");
    let skill_dir = home.path().join(".codebuddy/skills/unicode-boundary");
    std::fs::create_dir_all(&skill_dir).unwrap();
    let path = skill_dir.join("SKILL.md");
    std::fs::write(&path, &body).unwrap();

    let scan = cli()
        .args(["skill", "scan", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let scan: Value = serde_json::from_slice(&scan).unwrap();
    let skill = scan
        .as_array()
        .unwrap()
        .iter()
        .find(|skill| skill["slug"] == "unicode-boundary" && skill["harness"] == "codebuddy")
        .expect("native CodeBuddy skill remains discoverable");
    assert_eq!(skill["description"], description);
    cli()
        .args(["resume", "--harness", "codebuddy"])
        .assert()
        .success();
    cli().arg("status").assert().success();
    assert_eq!(std::fs::read_to_string(path).unwrap(), body);
}

#[test]
fn authored_resources_and_provenance_roundtrip_through_real_cli() {
    let (config, home) = homes();
    let project = tempfile::tempdir().unwrap();
    stateroot(config.path(), home.path(), project.path())
        .arg("init")
        .assert()
        .success();
    let input = json!({
        "slug": "cli-reuse", "skill_md": "---\nname: cli-reuse\ndescription: Read a retained resource\n---\nRead references/example.txt and report its value.\n",
        "files_base64": {"references/example.txt": "cmV1c2UtdmFsdWUK"},
        "evidence": [{"kind":"session","reference":"past-session","status":"historical","context":"full context survives"}]
    });
    let written = stateroot(config.path(), home.path(), project.path())
        .args(["skill", "write", "--input", "-", "--from", "codex"])
        .write_stdin(input.to_string())
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let written: Value = serde_json::from_slice(&written).unwrap();
    assert_eq!(written["lifecycle"], "active");
    let identity = written["package"]["identity_key"].as_str().unwrap();
    let digest = written["package"]["package_digest"].as_str().unwrap();
    let scan = stateroot(config.path(), home.path(), project.path())
        .args(["skill", "scan", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let scan: Value = serde_json::from_slice(&scan).unwrap();
    let row = scan
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["identity_key"] == identity)
        .unwrap();
    assert!(row.get("package_metadata").is_none());
    assert_eq!(row["files"].as_object().unwrap().len(), 2);
    let inspected = stateroot(config.path(), home.path(), project.path())
        .args([
            "skill",
            "show",
            identity,
            "--digest",
            digest,
            "--json",
            "--file",
            "references/example.txt",
            "--harness",
            "codex",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let inspected: Value = serde_json::from_slice(&inspected).unwrap();
    assert_eq!(inspected["package_metadata"]["evidence"], input["evidence"]);
    assert_eq!(inspected["content_base64"], "cmV1c2UtdmFsdWUK");
    assert_eq!(inspected["selector_state"], "explicit_selector");
    assert_eq!(inspected["selection"], "unobserved");
    assert_eq!(inspected["application"], "unobserved");
    assert_eq!(inspected["outcome"], "unobserved");
    assert!(inspected["projections"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["state"] == "projected"));
    stateroot(config.path(), home.path(), project.path())
        .args(["skill", "show", "cli-reuse"])
        .assert()
        .success()
        .stdout(predicates::str::contains("Read references/example.txt"));
    stateroot(config.path(), home.path(), project.path())
        .args(["skill", "show", identity, "--digest", "old-digest"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("changed_package"));
    stateroot(config.path(), home.path(), project.path())
        .args(["skill", "show", identity, "--file", "../outside"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("package-relative"));
    assert!(project
        .path()
        .join(".agents/skills/cli-reuse/references/example.txt")
        .is_file());
    // Legacy show accepted the canonical directory slug even when a friendly
    // frontmatter name supplied a different discovery slug.
    let alias = json!({"slug":"legacy-alias", "skill_md":"---\nname: Friendly Display\n---\nLegacy alias body.\n"});
    stateroot(config.path(), home.path(), project.path())
        .args(["skill", "write"])
        .write_stdin(alias.to_string())
        .assert()
        .success();
    stateroot(config.path(), home.path(), project.path())
        .args(["skill", "show", "legacy-alias"])
        .assert()
        .success()
        .stdout(predicates::str::contains("Legacy alias body"));
}

#[test]
fn legacy_requests_without_frontmatter_keep_canonical_package_identity() {
    let (config, home) = homes();
    let project = tempfile::tempdir().unwrap();
    stateroot(config.path(), home.path(), project.path())
        .arg("init")
        .assert()
        .success();
    for input in [
        json!({"slug":"demo", "skill_md":"# Demo\nDo the work.\n"}),
        json!({"slug":"named-demo", "name":"Optional author label", "skill_md":"# Named demo\nDo the work.\n"}),
    ] {
        let slug = input["slug"].as_str().unwrap();
        let output = stateroot(config.path(), home.path(), project.path())
            .args(["skill", "write", "--from", "codex"])
            .write_stdin(input.to_string())
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let written: Value = serde_json::from_slice(&output).unwrap();
        let package = &written["package"];
        assert_eq!(package["slug"], slug);
        // Optional `name` remains an author/audit label; it does not inject
        // frontmatter or alter the legacy scanner's directory-name fallback.
        assert_eq!(package["name"], slug);
        let invocation =
            format!("stateroot delegate --to codex --skill {slug} --task \"<microtask>\"");
        assert_eq!(package["native_invocation"], invocation);
        let scan = stateroot(config.path(), home.path(), project.path())
            .args(["skill", "scan", "--json"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let scan: Value = serde_json::from_slice(&scan).unwrap();
        let discovered = scan
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["identity_key"] == package["identity_key"])
            .unwrap();
        for field in [
            "slug",
            "name",
            "native_invocation",
            "identity_key",
            "package_digest",
        ] {
            assert_eq!(
                discovered[field], package[field],
                "{field} must survive publication"
            );
        }
        // Paths compare by components, never as strings (Windows separators
        // and drive forms differ legitimately across producers).
        assert_eq!(
            std::path::Path::new(discovered["source_path"].as_str().unwrap())
                .components()
                .collect::<Vec<_>>(),
            std::path::Path::new(package["source_path"].as_str().unwrap())
                .components()
                .collect::<Vec<_>>(),
            "source_path must survive publication"
        );
        stateroot(config.path(), home.path(), project.path())
            .args([
                "skill",
                "show",
                package["slug"].as_str().unwrap(),
                "--digest",
                package["package_digest"].as_str().unwrap(),
            ])
            .assert()
            .success()
            .stdout(input["skill_md"].as_str().unwrap().to_owned());
        stateroot(config.path(), home.path(), project.path())
            .args([
                "skill",
                "show",
                package["identity_key"].as_str().unwrap(),
                "--digest",
                package["package_digest"].as_str().unwrap(),
            ])
            .assert()
            .success()
            .stdout(input["skill_md"].as_str().unwrap().to_owned());
        let projected = project.path().join(".agents/skills").join(slug);
        assert_eq!(
            std::fs::read_to_string(projected.join("SKILL.md")).unwrap(),
            input["skill_md"].as_str().unwrap()
        );
        let sidecar: Value = serde_json::from_slice(
            &std::fs::read(projected.join(".stateroot-projection.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(sidecar["slug"], slug);
        assert_eq!(sidecar["native_invocation"], invocation);
        assert_eq!(sidecar["package_metadata"]["native_invocation"], invocation);
        assert!(!sidecar.to_string().contains("skill-authoring"));
    }
}

/// Guidance comparison against the pre-revision skill text: the old bundle
/// instructed agents to "answer or acknowledge each delivery" and to
/// acknowledge a reply "when reading it manually", without distinguishing a
/// simple receipt from an acknowledgement loop or protecting explicit
/// decisions and technical negotiation. This checks the packaged guidance
/// shipped by `init` against the practical scenarios: acknowledgement loop,
/// binding correction, legitimate prolonged negotiation, and worker-return
/// notification. It is a deterministic text contract only — it does not
/// measure model behavior, latency, or live session outcomes.
#[test]
fn packaged_skill_guidance_covers_coordination_scenarios() {
    let (config, home) = homes();
    let project = tempfile::tempdir().unwrap();
    stateroot(config.path(), home.path(), project.path())
        .arg("init")
        .assert()
        .success();
    let package = home.path().join(".stateroot/skills/stateroot");
    let skill = std::fs::read_to_string(package.join("SKILL.md")).expect("seeded SKILL.md");
    let protocol = std::fs::read_to_string(package.join("references/protocol.md"))
        .expect("seeded protocol reference");
    assert!(
        home.path()
            .join(".agents/skills/stateroot/SKILL.md")
            .is_file(),
        "the product skill projection is materialized"
    );
    let compact = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let skill = compact(&skill);
    let protocol = compact(&protocol);

    // Acknowledgement loop: old guidance required acknowledging every delivery
    // and replies; the revised text keeps a receipt optional and stops the loop.
    for legacy in [
        "Answer or acknowledge each delivery addressed to you independently.",
        "When reading a notice or reply early, acknowledge it in the addressed checkout.",
        "Acknowledge a reply with `stateroot peer ack <thread> --as <self>` when reading it manually.",
    ] {
        assert!(
            !skill.contains(legacy),
            "legacy acknowledgement-loop guidance remains: {legacy}"
        );
    }
    for required in [
        "A notification always warrants assessment and possible action, with no mandatory reply.",
        "silent `peer ack` only for a simple receipt when needed, and never acknowledge an acknowledgement.",
        "Never acknowledge an acknowledgement.",
    ] {
        assert!(
            skill.contains(required) || protocol.contains(required),
            "missing notification/acknowledgement guidance: {required}"
        );
    }
    // Early manual inspection still records a silent receipt so the notice is
    // not redelivered; the receipt is never a conversational acknowledgement.
    for required in [
        "so the receipt is recorded and it is not redelivered",
        "never a conversational reply",
    ] {
        assert!(
            skill.contains(required) || protocol.contains(required),
            "missing early-inspection receipt guidance: {required}"
        );
    }

    // Binding correction: the owner gets the change with explicit links, and
    // corrections stay distinct from decisions and urgent requests.
    for required in [
        "Keep corrections, decisions and unrelated urgent requests distinct.",
        "--relates-to <exchange> --relation correction|followup|retry|duplicate",
        "--worker-launch <uuid> --worker-attempt <n>",
        "--delegation <id>",
        "reuse the original `--request-id` only for an uncertain retry of the same send.",
    ] {
        assert!(
            skill.contains(required) || protocol.contains(required),
            "missing correction/link guidance: {required}"
        );
    }

    // Legitimate prolonged negotiation: explicit decisions, confirmations,
    // changed state and technical discussion remain unrestricted; no keyword
    // filters, budgets, turn caps, passive default or forced state lookup.
    for required in [
        "Explicit acceptance, requested confirmation, changed state and genuine technical discussion continue unrestricted",
        "do not apply keyword filters, budgets or turn caps, default to passivity, require a state lookup, add approvals or steer unrelated work",
    ] {
        assert!(
            skill.contains(required) || protocol.contains(required),
            "missing negotiation protection: {required}"
        );
    }

    // Worker-return notification: assessment and evidence inspection are
    // required, a reply is optional, and the worker link/coordination report
    // carries unknown evidence explicitly.
    for required in [
        "When the return notification arrives, inspect the retained outcome, root and `coordination` evidence before acting",
        "A worker-return notification warrants assessment and possible action, with no mandatory reply.",
        "worker_link",
        "selector",
        "unknowns",
    ] {
        assert!(
            skill.contains(required) || protocol.contains(required),
            "missing worker-return guidance: {required}"
        );
    }

    // Selection guidance: reuse an authoritative session, fresh peer, bounded
    // delegation or existing worker using actual state and evidence.
    for required in [
        "reuse an existing authoritative session at its exact address",
        "open a fresh focused peer with `peer create`",
        "use bounded `delegate` for an independent task",
        "return to an existing worker as `delegate:<exact-id>`",
        "Missing or unverified evidence stays unknown; never guess a recipient or replace a session automatically.",
        "Coordinate proactively at a material dependency, blocker, changed contract or decision that affects another owner.",
        "Address the exact owner directly within existing permissions",
        "Consolidate related questions into one message.",
        "warn the API owner before changing a shared contract",
        "Reuse the same `--request-id <uuid>` when retrying an uncertain send",
        "A delegation retry reuses its `--key <k>` (the delegation ID)",
    ] {
        assert!(
            skill.contains(required),
            "missing selection/proactive guidance: {required}"
        );
    }
}
