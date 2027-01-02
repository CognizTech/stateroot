#[path = "support/mod.rs"]
mod support;

use assert_cmd::Command;
use serde_json::Value;
use stateroot_core::peers::Mailbox;
use std::{
    fs,
    path::{Path, PathBuf},
};
use support::{homes, init_project};

fn stateroot(config_home: &Path, user_home: &Path, cwd: &Path) -> Command {
    let mut cmd = support::stateroot(config_home, user_home, cwd);
    cmd.env_remove("STATEROOT_DELEGATION_DEPTH");
    cmd
}

fn parse(stdout: &[u8]) -> Value {
    serde_json::from_slice(stdout).expect("json output")
}

fn find_files(root: &Path, name: &str, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            find_files(&path, name, found);
        } else if path.file_name().and_then(|s| s.to_str()) == Some(name) {
            found.push(path);
        }
    }
}

#[test]
fn peer_ask_reply_project_exchange_is_bidirectional_and_idempotent() {
    let (config, user) = homes();
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source project");
    let target = temp.path().join("target project");
    init_project(config.path(), user.path(), &source);
    init_project(config.path(), user.path(), &target);
    let source_mail = Mailbox::open(&source).unwrap();
    let target_mail = Mailbox::open(&target).unwrap();
    let sender = source_mail.join("cursor", "source-session").unwrap();
    let recipient = target_mail.join("cursor", "target-lead").unwrap();
    let other = target_mail.join("cursor", "other-session").unwrap();
    let alias = target_mail.join("cursor", &sender.session).unwrap();
    assert_ne!(alias.address, sender.address);
    let cli = |cwd: &Path| stateroot(config.path(), user.path(), cwd);
    let request_id = "01890b00-0000-7000-8000-0000000000a1";
    let request_simple = "01890b000000700080000000000000a1";

    let ask_to = |dir: &Path, text: &str| {
        let mut command = cli(&source);
        command
            .args([
                "peer",
                "ask",
                &recipient.address,
                text,
                "--as",
                &sender.address,
                "--to-project",
            ])
            .arg(dir)
            .args(["--request-id", request_id, "--json"]);
        command
    };
    let ask = |text: &str| ask_to(&target, text);

    cli(&source)
        .args([
            "peer",
            "ask",
            &recipient.address,
            "local misroute",
            "--as",
            &sender.address,
        ])
        .assert()
        .failure();
    ask_to(temp.path(), "unregistered target")
        .assert()
        .failure()
        .stderr(predicates::str::contains("destination is not registered"));
    cli(&source)
        .args([
            "peer",
            "ask",
            "trunk:cursor",
            "ambiguous",
            "--as",
            &sender.address,
            "--to-project",
        ])
        .arg(&target)
        .assert()
        .failure()
        .stderr(predicates::str::contains("exact peer address"));
    cli(&source)
        .args([
            "peer",
            "ask",
            &recipient.address,
            "same project",
            "--as",
            &sender.address,
            "--to-project",
        ])
        .arg(&source)
        .assert()
        .failure()
        .stderr(predicates::str::contains("within the same project"));
    cli(&source)
        .args([
            "peer",
            "ask",
            &alias.address,
            "same native session",
            "--as",
            &sender.address,
            "--to-project",
        ])
        .arg(&target)
        .assert()
        .failure()
        .stderr(predicates::str::contains("your own cursor session"));
    ask("plan request")
        .args(["--plan", "missing-plan"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("plan"));
    ask("linked request")
        .args(["--relates-to", "invalid-link"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("links"));

    let original = stateroot_core::config::lookup_project(config.path(), &target)
        .unwrap()
        .unwrap();
    let mut mismatched = original.clone();
    mismatched.project_id = "wrong-project-id".into();
    stateroot_core::config::register_project(config.path(), &target, mismatched).unwrap();
    ask("mismatched registry")
        .assert()
        .failure()
        .stderr(predicates::str::contains("identity differs"));
    stateroot_core::config::register_project(config.path(), &target, original).unwrap();
    assert!(target_mail.inbox(&recipient, 10).unwrap().is_empty());
    assert!(target_mail.inbox(&other, 10).unwrap().is_empty());

    let observe = || {
        let output = ask("Please assess this request.").assert().success();
        parse(&output.get_output().stdout)
    };
    let sent = observe();
    let thread = sent["thread"].as_str().unwrap().to_owned();
    assert_eq!(thread, format!("{request_simple}@{}", recipient.address));
    assert_eq!(sent["kind"], "question");
    assert_eq!(sent["one_way"], false);
    assert_eq!(sent["thread"], thread);
    assert_eq!(sent["to"], recipient.address);
    assert_eq!(sent["from"]["address"], sender.address);
    assert_eq!(sent["from_project"]["id"], source_mail.project_id());
    assert_eq!(sent["from_project"]["sender"]["address"], sender.address);
    assert!(sent["root"].is_null() && sent["plan"].is_null());
    assert_eq!(sent["delivery_state"], "queued");
    assert_eq!(sent["presented"], false);
    assert!(!sent
        .to_string()
        .contains(&source.to_string_lossy().to_string()));
    assert_eq!(observe(), sent);
    ask("Different text").assert().failure();
    assert!(source_mail.inbox(&sender, 10).unwrap().is_empty());
    assert!(target_mail.inbox(&other, 10).unwrap().is_empty());
    let pending = target_mail.inbox(&recipient, 10).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].kind, stateroot_core::peers::Kind::Question);
    assert!(!pending[0].one_way);
    assert_eq!(pending[0].text, "Please assess this request.");
    assert!(pending[0].root.is_none() && pending[0].plan.is_none());
    assert_eq!(pending[0].from.address, sender.address);
    assert_eq!(
        pending[0].from_project.as_ref().unwrap().id,
        source_mail.project_id()
    );

    let source_show = parse(
        &cli(&source)
            .args(["peer", "show", &thread, "--json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    );
    assert_eq!(source_show["status"], "queued");
    assert_eq!(
        source_show["question"]["message"]["text"],
        "Please assess this request."
    );
    assert!(source_show["question"]["message"]["root"].is_null());
    assert!(source_show["reply"].is_null());
    let target_show = parse(
        &cli(&target)
            .args(["peer", "show", &thread, "--json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    );
    assert_eq!(target_show["status"], "queued");
    assert!(target_show["reply"].is_null());

    cli(&target)
        .args(["peer", "receive", "--as", &recipient.address])
        .write_stdin(format!("{thread}\n"))
        .assert()
        .success();
    assert!(target_mail.delivery(&pending[0]).unwrap().presented);
    cli(&target)
        .args([
            "peer",
            "reply",
            &thread,
            "wrong sender",
            "--as",
            &other.address,
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("only the addressed peer"));
    cli(&source)
        .args([
            "peer",
            "reply",
            &thread,
            "wrong side",
            "--as",
            &sender.address,
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("only the addressed peer"));

    let answer = "Use the established default.";
    let reply = |text: &str| {
        let mut command = cli(&target);
        command.args([
            "peer",
            "reply",
            &thread,
            text,
            "--as",
            &recipient.address,
            "--json",
        ]);
        command
    };
    let output = reply(answer).assert().success();
    let reply_json = parse(&output.get_output().stdout);
    assert_eq!(reply_json["kind"], "reply");
    assert_eq!(reply_json["one_way"], false);
    assert_eq!(reply_json["thread"], thread);
    assert_eq!(reply_json["to"], sender.address);
    assert_eq!(reply_json["from"]["address"], recipient.address);
    assert_eq!(reply_json["from_project"]["id"], target_mail.project_id());
    assert_eq!(
        reply_json["from_project"]["sender"]["address"],
        recipient.address
    );
    assert!(reply_json["root"].is_null() && reply_json["plan"].is_null());
    assert_eq!(reply_json["links"]["responds_to"], thread);
    assert_eq!(reply_json["links"]["relation"], "return");
    assert_eq!(reply_json["links"]["request"], request_simple);
    assert!(reply_json["links"].get("plan").is_none());
    assert!(reply_json["links"].get("fork").is_none());
    assert_eq!(reply_json["delivery_state"], "queued");
    assert_eq!(reply_json["presented"], false);
    assert!(!reply_json
        .to_string()
        .contains(&target.to_string_lossy().to_string()));
    assert_eq!(
        parse(&reply(answer).assert().success().get_output().stdout),
        reply_json
    );
    reply("Different answer").assert().failure();
    assert!(target_mail.inbox(&recipient, 10).unwrap().is_empty());
    let replies = source_mail.inbox(&sender, 10).unwrap();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].kind, stateroot_core::peers::Kind::Reply);
    assert_eq!(replies[0].text, answer);
    assert_eq!(replies[0].to, sender.address);
    assert_eq!(replies[0].from.address, recipient.address);
    assert_eq!(
        replies[0].from_project.as_ref().unwrap().id,
        target_mail.project_id()
    );
    assert!(replies[0].root.is_none() && replies[0].plan.is_none());

    for (cwd, presented) in [(&source, false), (&target, false)] {
        let show = parse(
            &cli(cwd)
                .args(["peer", "show", &thread, "--json"])
                .assert()
                .success()
                .get_output()
                .stdout,
        );
        assert_eq!(show["status"], "answered");
        assert_eq!(show["reply"]["message"]["text"], answer);
        assert_eq!(show["reply"]["presented"], presented);
        assert_eq!(show["question"]["presented"], true);
    }
    cli(&source)
        .args(["peer", "receive", "--as", &sender.address])
        .write_stdin(format!("{thread}\n"))
        .assert()
        .success();
    assert!(source_mail.inbox(&sender, 10).unwrap().is_empty());
    let target_show = parse(
        &cli(&target)
            .args(["peer", "show", &thread, "--json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    );
    assert_eq!(target_show["reply"]["presented"], true);
    let retried = parse(&reply(answer).assert().success().get_output().stdout);
    assert_eq!(retried["thread"], thread);
    assert_eq!(retried["delivery_state"], "presented");
    assert_eq!(retried["presented"], true);
    reply("Different answer").assert().failure();
    assert!(source_mail.inbox(&sender, 10).unwrap().is_empty());

    let _ = observe();
    assert_eq!(source_mail.inbox(&sender, 10).unwrap().len(), 0);
    assert!(target_mail.inbox(&recipient, 10).unwrap().is_empty());
    let show = parse(
        &cli(&source)
            .args(["peer", "show", &thread, "--json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    );
    assert_eq!(show["reply"]["message"]["text"], answer);
}

#[test]
fn peer_project_reply_requires_pointer_and_registered_source() {
    let (config, user) = homes();
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source project");
    let target = temp.path().join("target project");
    init_project(config.path(), user.path(), &source);
    init_project(config.path(), user.path(), &target);
    let source_mail = Mailbox::open(&source).unwrap();
    let target_mail = Mailbox::open(&target).unwrap();
    let sender = source_mail.join("cursor", "source-session").unwrap();
    let recipient = target_mail.join("cursor", "target-lead").unwrap();
    let cli = |cwd: &Path| stateroot(config.path(), user.path(), cwd);
    let request_id = "01890b00-0000-7000-8000-0000000000b2";
    let output = cli(&source)
        .args([
            "peer",
            "ask",
            &recipient.address,
            "Please verify this request.",
            "--as",
            &sender.address,
            "--to-project",
        ])
        .arg(&target)
        .args(["--request-id", request_id, "--json"])
        .assert()
        .success();
    let thread = parse(&output.get_output().stdout)["thread"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut matches = Vec::new();
    find_files(
        &target.join(".stateroot/local/peers-v1"),
        &format!("{thread}.json"),
        &mut matches,
    );
    let incoming = matches
        .into_iter()
        .find(|path| path.parent().is_some_and(|dir| dir.ends_with("incoming")))
        .expect("incoming pointer");
    fs::remove_file(&incoming).unwrap();
    cli(&target)
        .args([
            "peer",
            "reply",
            &thread,
            "No verified pointer",
            "--as",
            &recipient.address,
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("pointer"));
    assert!(source_mail.inbox(&sender, 10).unwrap().is_empty());

    let output = cli(&source)
        .args([
            "peer",
            "ask",
            &recipient.address,
            "Please verify this request.",
            "--as",
            &sender.address,
            "--to-project",
        ])
        .arg(&target)
        .args(["--request-id", request_id, "--json"])
        .assert()
        .success();
    assert_eq!(parse(&output.get_output().stdout)["thread"], thread);
    let alias = temp.path().join("source alias");
    fs::create_dir_all(&alias).unwrap();
    stateroot_core::config::register_project(
        config.path(),
        &alias,
        stateroot_core::config::ProjectEntry {
            project_id: source_mail.project_id().into(),
            ..Default::default()
        },
    )
    .unwrap();
    cli(&target)
        .args([
            "peer",
            "reply",
            &thread,
            "Ambiguous source",
            "--as",
            &recipient.address,
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("ambiguous"));
    assert!(source_mail.inbox(&sender, 10).unwrap().is_empty());
    stateroot_core::config::unregister_project(config.path(), &alias).unwrap();
    stateroot_core::config::unregister_project(config.path(), &source).unwrap();
    cli(&source)
        .args([
            "peer",
            "ask",
            &recipient.address,
            "Unregistered source ask",
            "--as",
            &sender.address,
            "--to-project",
        ])
        .arg(&target)
        .args([
            "--request-id",
            "01890b00-0000-7000-8000-0000000000b4",
            "--json",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "source project is not registered",
        ));
    cli(&target)
        .args([
            "peer",
            "reply",
            &thread,
            "Unregistered source",
            "--as",
            &recipient.address,
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("not registered"));
    assert!(source_mail.inbox(&sender, 10).unwrap().is_empty());
    assert!(
        !target_mail
            .delivery(&target_mail.inbox(&recipient, 10).unwrap()[0])
            .unwrap()
            .presented
    );

    init_project(config.path(), user.path(), &source);
    let notice = cli(&source)
        .args([
            "peer",
            "notify",
            &recipient.address,
            "One-way update.",
            "--as",
            &sender.address,
            "--to-project",
        ])
        .arg(&target)
        .args([
            "--request-id",
            "01890b00-0000-7000-8000-0000000000b3",
            "--json",
        ])
        .assert()
        .success();
    let notice_thread = parse(&notice.get_output().stdout)["thread"]
        .as_str()
        .unwrap()
        .to_owned();
    cli(&target)
        .args([
            "peer",
            "reply",
            &notice_thread,
            "Not allowed",
            "--as",
            &recipient.address,
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("one-way"));
    assert!(source_mail.inbox(&sender, 10).unwrap().is_empty());
    let notice_show = parse(
        &cli(&target)
            .args(["peer", "show", &notice_thread, "--json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    );
    assert_eq!(notice_show["status"], "queued");
    assert_eq!(notice_show["question"]["message"]["one_way"], true);
    assert_eq!(
        notice_show["question"]["message"]["from_project"]["sender"]["address"],
        sender.address
    );
}
