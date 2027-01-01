//! Shared harness-CLI spawn-and-capture helper.
//!
//! Unlike `harness run` (which inherits stdio for an interactive session),
//! this launches a registry CLI with piped stdout/stderr and a `try_wait`
//! poll timeout, and returns everything the child produced. Init seeding
//! synthesis and `stateroot delegate` both build on it; pty-marked rows may
//! misbehave when piped — callers note and fall through honestly.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use stateroot_core::skill_federation::{build_launch_argv_from_spec_with_runtime, DelegationSpec};

/// Node-based programs on Windows commonly ship a .cmd shim next to
/// the extensionless Unix launcher. CreateProcess only tries .exe by default.
pub(super) fn program(program: &std::ffi::OsStr) -> std::path::PathBuf {
    #[cfg(windows)]
    {
        use std::{env, path::Path};
        let path = Path::new(program);
        let mut resolved = path.to_owned();
        if path.extension().is_none() {
            let search = env::var_os("PATH").unwrap_or_default();
            let dirs = if path.components().count() == 1 {
                env::split_paths(&search)
                    .filter(|d| d.is_absolute())
                    .collect::<Vec<_>>()
            } else {
                vec![std::path::PathBuf::new()]
            };
            if let Some(exe) = dirs
                .into_iter()
                .flat_map(|dir| {
                    ["exe", "com", "cmd", "bat"].map(|ext| dir.join(path).with_extension(ext))
                })
                .find(|p| p.is_file())
            {
                resolved = exe;
            }
        }
        resolved
    }
    #[cfg(not(windows))]
    program.into()
}

/// Launch policy layered onto a registry delegation spec.
#[derive(Debug, Default)]
pub struct LaunchPolicy {
    /// Explicitly selected skill paths added back per the registry policy.
    pub skill_paths: Vec<String>,
    /// Opt into the harness's own ambient skill discovery.
    pub ambient_skills: bool,
    /// Audited runtime option arguments inserted before the prompt.
    pub runtime_args: Vec<String>,
    /// Extra environment for the child (e.g. the delegation depth marker).
    pub env: Vec<(String, String)>,
}

/// Everything a piped harness-CLI run produced.
#[derive(Debug)]
pub struct HarnessOutput {
    /// Captured stdout (lossy UTF-8, trimmed).
    pub stdout: String,
    /// Captured stderr (lossy UTF-8, trimmed).
    pub stderr: String,
    /// Final exit status (`code()` is `None` when killed by a signal).
    pub status: ExitStatus,
    /// The run hit the timeout; the child was killed.
    pub timed_out: bool,
}

/// Kimi 2 runs unattended with --prompt alone and rejects --auto with it.
/// Older clients expose --print, which selects their headless approval mode.
pub(super) fn launch_argv(
    id: &str,
    spec: &DelegationSpec,
    prompt: Option<&str>,
    skills: &[String],
    ambient: bool,
    runtime_args: &[String],
) -> Option<Vec<String>> {
    let mut argv =
        build_launch_argv_from_spec_with_runtime(spec, prompt, skills, ambient, runtime_args)?;
    if id == "kimi" && prompt.is_some() {
        let program = program(argv[0].as_ref());
        let help = super::bounded_run(program.to_str()?, &["--help"], Duration::from_secs(4), true);
        if help
            .is_some_and(|h| h.success && h.stdout.split_whitespace().any(|arg| arg == "--print"))
        {
            argv.insert(1, "--print".into());
        }
    }
    Some(argv)
}

/// Remove competing caller overrides only from this child's environment.
pub(super) fn configure_native(cmd: &mut Command, harness: &str, one_shot: bool) -> Result<()> {
    // Independent workers must never answer as the desktop conversation
    // that launched them. Keep a genuinely separate CodeBuddy profile.
    cmd.env_remove("CODEBUDDY_SESSION_ID");
    if harness == "codebuddy" {
        if super::desktop::buddy_runtime() == Some("workbuddy") {
            cmd.env_remove("CODEBUDDY_CONFIG_DIR");
        }
        cmd.env_remove("WORKBUDDY_CONFIG_DIR");
    }
    if harness != "claude" {
        return Ok(());
    }
    if one_shot {
        cmd.env("STATEROOT_CLAUDE_ONESHOT", "1");
    } else {
        cmd.env_remove("STATEROOT_CLAUDE_ONESHOT");
    }
    // A per-launch native settings file takes precedence over user settings.
    // Pass only its absolute path, never credentials, on the command line.
    if let Some(settings) = std::env::var_os("STATEROOT_CLAUDE_SETTINGS") {
        let path = Path::new(&settings);
        anyhow::ensure!(
            path.is_absolute() && path.is_file(),
            "STATEROOT_CLAUDE_SETTINGS must name an existing absolute Claude settings file"
        );
        cmd.arg("--settings").arg(path);
        cmd.env_remove("STATEROOT_CLAUDE_SETTINGS");
    }
    let Ok(home) = stateroot_core::harness_install::home_dir() else {
        return Ok(());
    };
    let dir = stateroot_core::harness_install::paths::claude_root(&home);
    let Some(settings) = std::fs::read(dir.join("settings.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
    else {
        return Ok(());
    };
    let env = &settings["env"];
    let Some(base) = env["ANTHROPIC_BASE_URL"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
    else {
        return Ok(());
    };
    let different = std::env::var("ANTHROPIC_BASE_URL")
        .is_ok_and(|v| v.trim_end_matches('/') != base.trim_end_matches('/'));
    if different {
        cmd.env_remove("ANTHROPIC_BASE_URL");
    }
    if different || env["ANTHROPIC_API_KEY"].is_string() || env["ANTHROPIC_AUTH_TOKEN"].is_string()
    {
        for key in ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"] {
            cmd.env_remove(key);
        }
    }
    for key in [
        "ANTHROPIC_MODEL",
        "ANTHROPIC_DEFAULT_SONNET_MODEL",
        "ANTHROPIC_DEFAULT_OPUS_MODEL",
        "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    ] {
        if different || env[key].is_string() {
            cmd.env_remove(key);
        }
    }
    Ok(())
}

/// Launch harness `id` from its registry delegation `spec`, capturing piped
/// stdout/stderr. `Some(timeout)` kills the child past the deadline and
/// returns `timed_out`; `None` means no cap at all — the child runs to its
/// natural end (the async delegate's contract; the harness's own limits
/// belong to the harness). The timeout fact is returned, never an error, so
/// callers can record the outcome honestly.
pub fn run_capture(
    dir: &Path,
    id: &str,
    spec: &DelegationSpec,
    prompt: &str,
    policy: &LaunchPolicy,
    timeout: Option<Duration>,
) -> Result<HarnessOutput> {
    run_capture_inner(dir, id, spec, prompt, policy, timeout, false)
}

/// As [`run_capture`], but tee each harness stream to this process while it
/// runs. Delegation workers have stdout/stderr redirected to their durable
/// log, so this makes live agent work observable without giving up the final
/// captured result used for outcome records.
pub fn run_capture_streaming(
    dir: &Path,
    id: &str,
    spec: &DelegationSpec,
    prompt: &str,
    policy: &LaunchPolicy,
    timeout: Option<Duration>,
) -> Result<HarnessOutput> {
    run_capture_inner(dir, id, spec, prompt, policy, timeout, true)
}

fn run_capture_inner(
    dir: &Path,
    id: &str,
    spec: &DelegationSpec,
    prompt: &str,
    policy: &LaunchPolicy,
    timeout: Option<Duration>,
    stream_live: bool,
) -> Result<HarnessOutput> {
    let argv = launch_argv(
        id,
        spec,
        Some(prompt),
        &policy.skill_paths,
        policy.ambient_skills,
        &policy.runtime_args,
    )
    .ok_or_else(|| anyhow::anyhow!("harness `{id}` has no launch command"))?;
    let (command, args) = argv
        .split_first()
        .ok_or_else(|| anyhow::anyhow!("harness `{id}` produced an empty launch command"))?;
    let started = Instant::now();
    let launch_dir = stateroot_core::path_identity::native_launch_directory(dir);
    let mut child_cmd = Command::new(program(command.as_ref()));
    configure_native(&mut child_cmd, id, true)?;
    let mut child = child_cmd
        .args(args)
        .current_dir(&launch_dir)
        .envs(policy.env.iter().map(|(k, v)| (k, v)))
        .env("PWD", &launch_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let deadline = timeout.map(|cap| started + cap);
    if stream_live {
        // Start draining immediately. Waiting for `try_wait` first would
        // recreate the invisible-buffering failure this mode exists to fix.
        let out_reader = tee_reader(child.stdout.take().expect("stdout piped"), false);
        let err_reader = tee_reader(child.stderr.take().expect("stderr piped"), true);
        let timed_out = wait_for_child(&mut child, deadline)?;
        let status = child.wait()?;
        let stdout = out_reader.join().unwrap_or_default();
        let stderr = err_reader.join().unwrap_or_default();
        return Ok(HarnessOutput {
            stdout: String::from_utf8_lossy(&stdout).trim().to_string(),
            stderr: String::from_utf8_lossy(&stderr).trim().to_string(),
            status,
            timed_out,
        });
    }
    let timed_out = wait_for_child(&mut child, deadline)?;
    let output = child.wait_with_output()?;
    Ok(HarnessOutput {
        stdout: String::from_utf8_lossy(&output.stdout).trim().to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        status: output.status,
        timed_out,
    })
}

fn wait_for_child(child: &mut std::process::Child, deadline: Option<Instant>) -> Result<bool> {
    let timed_out = loop {
        if child.try_wait()?.is_some() {
            break false;
        }
        if let Some(deadline) = deadline {
            if Instant::now() >= deadline {
                let _ = child.kill();
                break true;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    Ok(timed_out)
}

/// Drain one child stream so a chatty harness cannot block on a full pipe,
/// while also forwarding bytes to the delegated worker's redirected stream.
fn tee_reader<R: Read + Send + 'static>(
    mut reader: R,
    is_stderr: bool,
) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut captured = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            let n = match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            captured.extend_from_slice(&buf[..n]);
            if is_stderr {
                let mut sink = std::io::stderr();
                let _ = sink.write_all(&buf[..n]);
                let _ = sink.flush();
            } else {
                let mut sink = std::io::stdout();
                let _ = sink.write_all(&buf[..n]);
                let _ = sink.flush();
            }
        }
        captured
    })
}
