//! First-class peer attachments over the locally compiled CLI and isolated fixtures.

#[path = "support/mod.rs"]
mod support;

use serde_json::Value;
use std::path::{Path, PathBuf};
use support::{homes, init_project};

fn stateroot(config_home: &Path, user_home: &Path, cwd: &Path) -> assert_cmd::Command {
    support::stateroot(config_home, user_home, cwd)
}

fn parse(output: &[u8]) -> Value {
    serde_json::from_slice(output).expect("json")
}

fn join(config: &Path, user: &Path, project: &Path, harness: &str, session: &str) -> String {
    let output = stateroot(config, user, project)
        .args([
            "peer",
            "join",
            "--harness",
            harness,
            "--session",
            session,
            "--json",
        ])
        .assert()
        .success();
    parse(&output.get_output().stdout)["peer"]["address"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn mailbox_text(project: &Path) -> String {
    fn walk(dir: &Path, out: &mut String) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if let Ok(bytes) = std::fs::read(&path) {
                out.push_str(&String::from_utf8_lossy(&bytes));
            }
        }
    }
    let mut text = String::new();
    walk(
        &stateroot_core::local_store::root(project).join("local/peers-v1"),
        &mut text,
    );
    text
}

#[test]
fn peer_attachments_round_trip_through_ask_notify_reply_and_fetch() {
    let (config, user) = homes();
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    init_project(config.path(), user.path(), &project);
    let sender = join(config.path(), user.path(), &project, "cursor", "sender");
    let receiver = join(config.path(), user.path(), &project, "codex", "receiver");
    let stranger = join(config.path(), user.path(), &project, "codex", "stranger");

    let files = temp.path().join("sender-files");
    std::fs::create_dir_all(files.join("dup")).unwrap();
    let unicode = files.join("报告.bin");
    let twin = files.join("dup").join("报告.bin");
    let notes = files.join("notes.txt");
    std::fs::write(&unicode, b"\0\xffhello").unwrap();
    std::fs::write(&twin, b"\0\xffhello").unwrap();
    std::fs::write(&notes, b"plain").unwrap();

    let request = "01890b00-0000-7000-8000-0000000000aa";
    let asked = stateroot(config.path(), user.path(), &project)
        .args([
            "peer",
            "ask",
            &receiver,
            "please inspect",
            "--as",
            &sender,
            "--request-id",
            request,
            "--attach",
        ])
        .arg(&unicode)
        .arg("--attach")
        .arg(&twin)
        .arg("--attach")
        .arg(&notes)
        .arg("--json")
        .assert()
        .success();
    let question = parse(&asked.get_output().stdout);
    let thread = question["thread"].as_str().unwrap().to_owned();
    assert_eq!(question["attachments"].as_array().unwrap().len(), 3);
    assert_eq!(question["attachments"][0]["name"], "报告.bin");
    assert_eq!(question["attachments"][1]["name"], "报告.bin");
    assert_eq!(
        question["attachments"][0]["sha256"],
        question["attachments"][1]["sha256"]
    );
    let sha = question["attachments"][0]["sha256"].as_str().unwrap();
    assert_eq!(sha.len(), 64);
    assert!(sha
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
    assert!(question["attachments"][0]["reference"]
        .as_str()
        .unwrap()
        .starts_with("native:"));
    assert!(question["attachments"][0]["bytes"].as_u64().is_some());
    assert!(question["attachments"][0]["expires_at"]
        .as_str()
        .unwrap()
        .ends_with('Z'));
    let stored = mailbox_text(&project);
    assert!(
        !stored.contains(files.to_str().unwrap()),
        "sender absolute path must not be stored"
    );

    let inbox = parse(
        &stateroot(config.path(), user.path(), &project)
            .args(["peer", "inbox", "--as", &receiver, "--json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    );
    assert_eq!(inbox[0]["attachments"].as_array().unwrap().len(), 3);
    let inbox_text = String::from_utf8(
        stateroot(config.path(), user.path(), &project)
            .args(["peer", "inbox", "--as", &receiver])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(inbox_text.contains("Attachments (3)"));
    assert!(inbox_text.contains("报告.bin"));
    assert!(inbox_text.contains(&format!(
        "stateroot peer fetch {thread} --index 1 --out PATH --as {receiver}"
    )));

    let show = String::from_utf8(
        stateroot(config.path(), user.path(), &project)
            .args(["peer", "show", &thread])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(show.contains("Attachments (3)"));

    let retry = parse(
        &stateroot(config.path(), user.path(), &project)
            .args([
                "peer",
                "ask",
                &receiver,
                "please inspect",
                "--as",
                &sender,
                "--request-id",
                request,
                "--attach",
            ])
            .arg(&unicode)
            .arg("--attach")
            .arg(&twin)
            .arg("--attach")
            .arg(&notes)
            .arg("--json")
            .assert()
            .success()
            .get_output()
            .stdout,
    );
    assert_eq!(retry["thread"], thread);
    assert_eq!(retry["attachments"], question["attachments"]);

    std::fs::write(&notes, b"changed").unwrap();
    stateroot(config.path(), user.path(), &project)
        .args([
            "peer",
            "ask",
            &receiver,
            "please inspect",
            "--as",
            &sender,
            "--request-id",
            request,
            "--attach",
        ])
        .arg(&unicode)
        .arg("--attach")
        .arg(&twin)
        .arg("--attach")
        .arg(&notes)
        .assert()
        .failure();
    std::fs::write(&notes, b"plain").unwrap();

    let out = temp.path().join("fetched.bin");
    stateroot(config.path(), user.path(), &project)
        .args(["peer", "fetch", &thread, "--index", "1", "--out"])
        .arg(&out)
        .args(["--as", &receiver])
        .assert()
        .success();
    assert_eq!(std::fs::read(&out).unwrap(), b"\0\xffhello");

    stateroot(config.path(), user.path(), &project)
        .args(["peer", "fetch", &thread, "--index", "1", "--out"])
        .arg(&out)
        .args(["--as", &receiver])
        .assert()
        .failure();

    let stolen = temp.path().join("stolen.bin");
    stateroot(config.path(), user.path(), &project)
        .args(["peer", "fetch", &thread, "--index", "1", "--out"])
        .arg(&stolen)
        .args(["--as", &sender])
        .assert()
        .failure();
    stateroot(config.path(), user.path(), &project)
        .args(["peer", "fetch", &thread, "--index", "1", "--out"])
        .arg(&stolen)
        .args(["--as", &stranger])
        .assert()
        .failure();
    assert!(!stolen.exists());

    #[cfg(unix)]
    {
        let link = temp.path().join("link-out");
        std::os::unix::fs::symlink(temp.path().join("missing-target"), &link).unwrap();
        stateroot(config.path(), user.path(), &project)
            .args(["peer", "fetch", &thread, "--index", "2", "--out"])
            .arg(&link)
            .args(["--as", &receiver])
            .assert()
            .failure();
        let src_link = files.join("link.bin");
        std::os::unix::fs::symlink(&unicode, &src_link).unwrap();
        stateroot(config.path(), user.path(), &project)
            .args([
                "peer",
                "notify",
                &receiver,
                "no symlink",
                "--as",
                &sender,
                "--attach",
            ])
            .arg(&src_link)
            .assert()
            .failure();
    }

    let reply_file = files.join("answer.dat");
    std::fs::write(&reply_file, [0_u8, 1, 2, 255]).unwrap();
    let replied = parse(
        &stateroot(config.path(), user.path(), &project)
            .args([
                "peer", "reply", &thread, "done", "--as", &receiver, "--attach",
            ])
            .arg(&reply_file)
            .arg("--json")
            .assert()
            .success()
            .get_output()
            .stdout,
    );
    assert_eq!(replied["attachments"][0]["name"], "answer.dat");
    let reply_out = temp.path().join("answer.dat");
    stateroot(config.path(), user.path(), &project)
        .args(["peer", "fetch", &thread, "--index", "1", "--out"])
        .arg(&reply_out)
        .args(["--as", &sender])
        .assert()
        .success();
    assert_eq!(std::fs::read(&reply_out).unwrap(), [0_u8, 1, 2, 255]);

    let notice_file = files.join("notice.txt");
    std::fs::write(&notice_file, "notice-bytes").unwrap();
    let noticed = parse(
        &stateroot(config.path(), user.path(), &project)
            .args([
                "peer", "notify", &receiver, "one way", "--as", &sender, "--attach",
            ])
            .arg(&notice_file)
            .arg("--json")
            .assert()
            .success()
            .get_output()
            .stdout,
    );
    assert_eq!(noticed["attachments"][0]["name"], "notice.txt");
}

#[test]
fn cross_project_notice_carries_attachments_without_sender_path() {
    let (config, user) = homes();
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let target = temp.path().join("target");
    init_project(config.path(), user.path(), &source);
    init_project(config.path(), user.path(), &target);
    let sender = join(config.path(), user.path(), &source, "cursor", "sender");
    let lead = join(config.path(), user.path(), &target, "codex", "lead");
    let payload = temp.path().join("cross.bin");
    std::fs::write(&payload, b"cross-bytes\0").unwrap();
    let sent = parse(
        &stateroot(config.path(), user.path(), &source)
            .args([
                "peer",
                "notify",
                &lead,
                "please review",
                "--as",
                &sender,
                "--to-project",
            ])
            .arg(&target)
            .arg("--attach")
            .arg(&payload)
            .arg("--json")
            .assert()
            .success()
            .get_output()
            .stdout,
    );
    let thread = sent["thread"].as_str().unwrap();
    assert_eq!(sent["attachments"][0]["name"], "cross.bin");
    assert!(!mailbox_text(&target).contains(payload.to_str().unwrap()));
    let out = temp.path().join("cross-out.bin");
    stateroot(config.path(), user.path(), &target)
        .args(["peer", "fetch", thread, "--index", "1", "--out"])
        .arg(&out)
        .args(["--as", &lead])
        .assert()
        .success();
    assert_eq!(std::fs::read(&out).unwrap(), b"cross-bytes\0");
    stateroot(config.path(), user.path(), &source)
        .args(["peer", "fetch", thread, "--index", "1", "--out"])
        .arg(temp.path().join("wrong-project.bin"))
        .args(["--as", &sender])
        .assert()
        .failure();
}

#[test]
fn fetch_requires_the_receiving_checkout() {
    let (config, user) = homes();
    let temp = tempfile::tempdir().unwrap();
    let trunk = temp.path().join("trunk");
    let fork = temp.path().join("backend");
    init_project(config.path(), user.path(), &trunk);
    stateroot(config.path(), user.path(), &trunk)
        .args(["snap", "--reason", "base"])
        .assert()
        .success();
    let base = stateroot_core::roots::latest_root(&trunk).unwrap().unwrap();
    stateroot(config.path(), user.path(), &trunk)
        .args(["fork", &base, "--name", "backend", "--worktree"])
        .arg(&fork)
        .assert()
        .success();
    let sender = join(config.path(), user.path(), &trunk, "cursor", "sender");
    let receiver = join(config.path(), user.path(), &fork, "codex", "backend");
    let file = temp.path().join("fork.txt");
    std::fs::write(&file, b"fork-bytes").unwrap();
    let sent = parse(
        &stateroot(config.path(), user.path(), &trunk)
            .args([
                "peer",
                "ask",
                &receiver,
                "from trunk",
                "--as",
                &sender,
                "--attach",
            ])
            .arg(&file)
            .arg("--json")
            .assert()
            .success()
            .get_output()
            .stdout,
    );
    let thread = sent["thread"].as_str().unwrap();
    stateroot(config.path(), user.path(), &trunk)
        .args(["peer", "fetch", thread, "--index", "1", "--out"])
        .arg(temp.path().join("wrong-checkout.txt"))
        .args(["--as", &receiver])
        .assert()
        .failure();
    let out: PathBuf = temp.path().join("right-checkout.txt");
    stateroot(config.path(), user.path(), &fork)
        .args(["peer", "fetch", thread, "--index", "1", "--out"])
        .arg(&out)
        .args(["--as", &receiver])
        .assert()
        .success();
    assert_eq!(std::fs::read(&out).unwrap(), b"fork-bytes");
}

#[test]
fn peer_cross_project_files_follow_only_the_addressed_leg() {
    let (config, user) = homes();
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("source project");
    let dst = tmp.path().join("review project");
    let (config, user) = (config.path(), user.path());
    init_project(config, user, &src);
    init_project(config, user, &dst);
    let sender = join(config, user, &src, "cursor", "writer");
    let lead = join(config, user, &dst, "cursor", "reviewer");
    let unrelated = join(config, user, &src, "cursor", "observer");
    let input = src.join("input.bin");
    let response = dst.join("意见.bin");
    std::fs::write(&input, b"hello\0\xff").unwrap();
    std::fs::write(&response, b"\x03\x02\x01").unwrap();
    let ask = || {
        let mut cmd = stateroot(config, user, &src);
        cmd.args([
            "peer",
            "ask",
            &lead,
            "Check this",
            "--as",
            &sender,
            "--to-project",
        ])
        .arg(&dst)
        .args([
            "--request-id",
            "01890b00-0000-7000-8000-000000000002",
            "--attach",
        ])
        .arg(&input)
        .arg("--json");
        cmd
    };
    let question = parse(&ask().assert().success().get_output().stdout);
    let thread = question["thread"].as_str().unwrap();
    let retry = parse(&ask().assert().success().get_output().stdout);
    assert_eq!(retry["attachments"], question["attachments"]);
    assert!(question["work_id"].is_null());
    assert!(!mailbox_text(&dst).contains(src.to_str().unwrap()));
    std::fs::write(&input, b"changed").unwrap();
    ask().assert().failure();
    std::fs::remove_file(&input).unwrap();
    let fetch = |dir: &Path, who: &str, output: &str| {
        let mut cmd = stateroot(config, user, dir);
        cmd.args([
            "peer", "fetch", thread, "--as", who, "--index", "1", "--out", output,
        ]);
        cmd
    };
    fetch(&dst, &lead, "received.bin")
        .env("CURSOR_CONVERSATION_ID", "another")
        .assert()
        .failure();
    fetch(&dst, &lead, "received.bin").assert().success();
    assert_eq!(
        std::fs::read(dst.join("received.bin")).unwrap(),
        b"hello\0\xff"
    );
    let reply = || {
        let mut cmd = stateroot(config, user, &dst);
        cmd.args([
            "peer", "reply", thread, "Reviewed", "--as", &lead, "--attach",
        ])
        .arg(&response)
        .arg("--json");
        cmd
    };
    let answer = parse(&reply().assert().success().get_output().stdout);
    assert_eq!(answer["kind"], "reply");
    assert_eq!(answer["to"], sender);
    assert_eq!(answer["attachments"][0]["name"], "意见.bin");
    assert!(answer["work_id"].is_null());
    reply().assert().success();
    std::fs::remove_file(response).unwrap();
    fetch(&src, &unrelated, "answer.bin").assert().failure();
    fetch(&src, &sender, "answer.bin").assert().success();
    assert_eq!(
        std::fs::read(src.join("answer.bin")).unwrap(),
        b"\x03\x02\x01"
    );
    for dir in [&src, &dst] {
        let exchange = parse(
            &stateroot(config, user, dir)
                .args(["peer", "show", thread, "--json"])
                .assert()
                .success()
                .get_output()
                .stdout,
        );
        assert_eq!(exchange["status"], "answered");
        assert_eq!(
            exchange["reply"]["message"]["attachments"],
            answer["attachments"]
        );
    }
}
