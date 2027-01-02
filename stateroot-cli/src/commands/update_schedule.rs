//! OS-level periodic self-update: a per-user scheduler entry that runs
//! `stateroot self-update` once a day whether or not anyone ever invokes
//! the CLI. Command-triggered checks only reach interactive users — the
//! passive install base never runs an eligible command, so without this it
//! drifts on old versions forever (the v0.1.15 starvation, 2026-09-13).
//!
//! Registered from `stateroot install`; `rearm_install` re-runs install
//! after every successful self-update, so the entry self-heals across
//! versions. Honors every updater opt-out (`STATEROOT_NO_AUTO_UPDATE`,
//! config `[update] enabled = false`, `STATEROOT_DISABLE_SCHEDULED_UPDATE`,
//! and the test harness) — scheduling is best-effort and never fails the
//! calling command.

use std::path::{Path, PathBuf};

use anyhow::Result;
#[cfg(test)]
use stateroot_core::continuity;

use super::update;
use super::Ctx;

const TASK_NAME: &str = "StateRoot Update";
const WINDOWS_LAUNCHER: &str = "update-scheduled.js";
const LAUNCHD_LABEL: &str = "dev.stateroot.selfupdate";
const CRON_MARKER: &str = "# stateroot-selfupdate";
const DAY_SECS: u64 = 86_400;
const CLOUD_OWNED_SCHEDULE_SKIP: &str = "skipped: Cloud-owned (+cloud marker) continuity service is configured; standalone auto-update schedule left unchanged (run `stateroot service install` explicitly to migrate)";

fn cloud_owned(ctx: &Ctx) -> bool {
    super::service::protected_service(&ctx.config_dir)
}

fn schedule_skip_detail(ctx: &Ctx) -> String {
    let assessment = super::service::ownership_assessment(&ctx.config_dir);
    if assessment.marker_cloud {
        CLOUD_OWNED_SCHEDULE_SKIP.to_string()
    } else {
        format!(
            "skipped: {} continuity service is configured; standalone auto-update schedule left unchanged. {}",
            if assessment.cloud {
                "Cloud-owned (durable owner record)"
            } else {
                "unknown-ownership"
            },
            assessment.recovery
        )
    }
}

/// `stateroot install` hook point: register the daily schedule, best-effort.
/// The caller owns reporting so machine-mode stdout stays a JSON document.
pub fn ensure_registered(ctx: &Ctx) -> Option<Result<String>> {
    if cloud_owned(ctx) {
        return Some(Ok(schedule_skip_detail(ctx)));
    }
    // Older updaters set NO_AUTO_UPDATE for the install subprocess to
    // prevent recursion. A re-arm may still replace its Windows task.
    let windows_rearm =
        cfg!(windows) && std::env::var("STATEROOT_INSTALL_VIA").as_deref() == Ok("self_update");
    if skip(ctx, windows_rearm) {
        return None;
    }
    Some(register(ctx))
}

/// `stateroot self-update --schedule <install|remove|status>`.
pub fn manage(ctx: &Ctx, action: ScheduleAction) -> Result<()> {
    match action {
        ScheduleAction::Install => {
            if cloud_owned(ctx) {
                println!("auto-update schedule: {}", schedule_skip_detail(ctx));
                return Ok(());
            }
            if skip(ctx, false) {
                println!("auto-update schedule: skipped (auto-update is disabled)");
                return Ok(());
            }
            let detail = register(ctx)?;
            println!("auto-update schedule: {detail}");
        }
        ScheduleAction::Remove => {
            if cloud_owned(ctx) {
                println!("auto-update schedule: {}", schedule_skip_detail(ctx));
                return Ok(());
            }
            match remove(ctx)? {
                Some(detail) => println!("auto-update schedule: removed ({detail})"),
                None => println!("auto-update schedule: nothing registered"),
            }
        }
        ScheduleAction::Status => println!("auto-update schedule: {}", status(ctx)),
    }
    Ok(())
}

#[derive(clap::ValueEnum, Clone, Copy, Debug)]
pub enum ScheduleAction {
    Install,
    Remove,
    Status,
}

fn skip(ctx: &Ctx, windows_rearm: bool) -> bool {
    cloud_owned(ctx)
        || !ctx.config.update.enabled
        || (!windows_rearm && update::disabled(ctx))
        || std::env::var_os("STATEROOT_DISABLE_SCHEDULED_UPDATE").is_some()
        || std::env::var_os("STATEROOT_TEST_CMD_PROBES").is_some()
}

fn log_path(ctx: &Ctx) -> PathBuf {
    ctx.config_dir.join("update-scheduled.log")
}

/// Stable per-machine fire time (herd jitter without central coordination):
/// derived from the install path, so reinstalls keep the same slot.
fn fire_time(exe: &Path) -> (u64, u64) {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in exe.to_string_lossy().bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    (9 + hash % 12, hash % 60)
}

// ---------------------------------------------------------------------------
// Registration descriptors (pure — unit-tested on every OS).
// ---------------------------------------------------------------------------

/// Task Scheduler starts a GUI script host so it never allocates a console.
fn schtasks_args(exe: &Path, launcher: &Path) -> Vec<String> {
    let (hour, minute) = fire_time(exe);
    vec![
        "/create".into(),
        "/f".into(),
        "/tn".into(),
        TASK_NAME.into(),
        "/sc".into(),
        "daily".into(),
        "/st".into(),
        format!("{hour:02}:{minute:02}"),
        "/tr".into(),
        format!("wscript.exe //B //nologo \"{}\"", launcher.display()),
    ]
}

fn windows_launcher(exe: &Path, config_dir: &Path, log: &Path) -> String {
    let literal = |path: &Path| {
        // JScript string literals also need their Unicode line delimiters escaped.
        serde_json::Value::String(path.to_string_lossy().into_owned())
            .to_string()
            .replace('\u{2028}', "\\u2028")
            .replace('\u{2029}', "\\u2029")
    };
    // Expand paths through cmd's delayed expansion so metacharacters in a
    // user's paths are not reinterpreted. Keep Task Scheduler's exit status.
    let command = serde_json::Value::String(
        r#"cmd.exe /d /s /v:on /c ""!STATEROOT_UPDATE_EXE!" self-update >> "!STATEROOT_UPDATE_LOG!" 2>&1""#
            .into(),
    );
    format!(
        "var shell = new ActiveXObject(\"WScript.Shell\");\r\n\
         var env = shell.Environment(\"PROCESS\");\r\n\
         env(\"STATEROOT_HOME\") = {};\r\n\
         env(\"STATEROOT_UPDATE_EXE\") = {};\r\n\
         env(\"STATEROOT_UPDATE_LOG\") = {};\r\n\
         WScript.Quit(shell.Run({command}, 0, true));\r\n",
        literal(config_dir),
        literal(exe),
        literal(log),
    )
}

fn write_windows_launcher(path: &Path, exe: &Path, config_dir: &Path, log: &Path) -> Result<()> {
    let script = windows_launcher(exe, config_dir, log);
    let mut bytes = vec![0xff, 0xfe];
    bytes.extend(script.encode_utf16().flat_map(u16::to_le_bytes));
    stateroot_core::safe_io::atomic_replace(path, &bytes)?;
    Ok(())
}

/// Linux cron line (idempotency via the trailing marker comment).
fn cron_line(exe: &Path, log: &Path) -> String {
    let (hour, minute) = fire_time(exe);
    format!(
        "{minute} {hour} * * * \"{}\" self-update >> \"{}\" 2>&1 {CRON_MARKER}",
        exe.display(),
        log.display()
    )
}

/// macOS launchd agent plist (StartInterval = daily).
fn launchd_plist(exe: &Path, log: &Path) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{LAUNCHD_LABEL}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{}</string>
        <string>self-update</string>
    </array>
    <key>StartInterval</key>
    <integer>{DAY_SECS}</integer>
    <key>RunAtLoad</key>
    <false/>
    <key>StandardOutPath</key>
    <string>{}</string>
    <key>StandardErrorPath</key>
    <string>{}</string>
</dict>
</plist>
"#,
        exe.display(),
        log.display(),
        log.display()
    )
}

fn launchd_plist_path() -> Option<PathBuf> {
    let home = stateroot_core::harness_install::home_dir().ok()?;
    Some(
        home.join("Library")
            .join("LaunchAgents")
            .join(format!("{LAUNCHD_LABEL}.plist")),
    )
}

// ---------------------------------------------------------------------------
// OS operations.
// ---------------------------------------------------------------------------

fn register(ctx: &Ctx) -> Result<String> {
    if cloud_owned(ctx) {
        anyhow::bail!("{}", schedule_skip_detail(ctx));
    }
    let exe = std::env::current_exe()?;
    if cfg!(target_os = "windows") {
        std::fs::create_dir_all(&ctx.config_dir)?;
        let launcher = ctx.config_dir.join(WINDOWS_LAUNCHER);
        write_windows_launcher(&launcher, &exe, &ctx.config_dir, &log_path(ctx))?;
        let args = schtasks_args(&exe, &launcher);
        run_quiet("schtasks", &args)?;
        Ok(format!(
            "registered Windows task `{TASK_NAME}` (daily, runs `self-update`)"
        ))
    } else if cfg!(target_os = "macos") {
        let plist = launchd_plist_path()
            .ok_or_else(|| anyhow::anyhow!("could not resolve ~/Library/LaunchAgents"))?;
        if let Some(parent) = plist.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&plist, launchd_plist(&exe, &log_path(ctx)))?;
        let uid = String::from_utf8(run_output("id", &["-u"])?)?;
        let uid = uid.trim();
        let domain = format!("gui/{uid}");
        // Re-registering must replace, not stack: bootout first, ignore absence.
        let _ = run_quiet(
            "launchctl",
            ["bootout", &format!("{domain}/{LAUNCHD_LABEL}")],
        );
        run_quiet(
            "launchctl",
            ["bootstrap", &domain, &plist.to_string_lossy()],
        )?;
        Ok(format!(
            "registered launchd agent `{LAUNCHD_LABEL}` (daily, runs `self-update`)"
        ))
    } else {
        let line = cron_line(&exe, &log_path(ctx));
        let existing = run_output("crontab", &["-l"]).unwrap_or_default();
        let existing_text = String::from_utf8_lossy(&existing);
        let kept: Vec<&str> = existing_text
            .lines()
            .filter(|l| !l.contains(CRON_MARKER))
            .collect();
        let mut next = kept.join("\n");
        if !next.is_empty() {
            next.push('\n');
        }
        next.push_str(&line);
        next.push('\n');
        run_stdin("crontab", &["-"], next.as_bytes())?;
        Ok("registered cron entry (daily, runs `self-update`)".to_string())
    }
}

fn remove(ctx: &Ctx) -> Result<Option<String>> {
    if cloud_owned(ctx) {
        anyhow::bail!("{}", schedule_skip_detail(ctx));
    }
    if cfg!(target_os = "windows") {
        match run_quiet("schtasks", ["/delete", "/f", "/tn", TASK_NAME]) {
            Ok(()) => {
                let _ = std::fs::remove_file(ctx.config_dir.join(WINDOWS_LAUNCHER));
                Ok(Some(format!("Windows task `{TASK_NAME}`")))
            }
            Err(_) => Ok(None),
        }
    } else if cfg!(target_os = "macos") {
        let Some(plist) = launchd_plist_path() else {
            return Ok(None);
        };
        if !plist.exists() {
            return Ok(None);
        }
        let uid = String::from_utf8(run_output("id", &["-u"])?)?;
        let _ = run_quiet(
            "launchctl",
            ["bootout", &format!("gui/{}/{LAUNCHD_LABEL}", uid.trim())],
        );
        std::fs::remove_file(&plist)?;
        Ok(Some(format!("launchd agent `{LAUNCHD_LABEL}`")))
    } else {
        let existing = run_output("crontab", &["-l"]).unwrap_or_default();
        let text = String::from_utf8_lossy(&existing);
        if !text.contains(CRON_MARKER) {
            return Ok(None);
        }
        let kept: Vec<&str> = text.lines().filter(|l| !l.contains(CRON_MARKER)).collect();
        let mut next = kept.join("\n");
        if !next.is_empty() {
            next.push('\n');
        }
        run_stdin("crontab", &["-"], next.as_bytes())?;
        Ok(Some("cron entry".to_string()))
    }
}

fn status(ctx: &Ctx) -> String {
    if cloud_owned(ctx) {
        return schedule_skip_detail(ctx);
    }
    if cfg!(target_os = "windows") {
        match run_quiet("schtasks", ["/query", "/tn", TASK_NAME]) {
            Ok(()) => format!("registered (Windows task `{TASK_NAME}`, daily)"),
            Err(_) => "not registered".to_string(),
        }
    } else if cfg!(target_os = "macos") {
        match launchd_plist_path() {
            Some(plist) if plist.exists() => {
                format!("registered (launchd plist {}, daily)", plist.display())
            }
            _ => "not registered".to_string(),
        }
    } else {
        let existing = run_output("crontab", &["-l"]).unwrap_or_default();
        if String::from_utf8_lossy(&existing).contains(CRON_MARKER) {
            "registered (cron, daily)".to_string()
        } else {
            "not registered".to_string()
        }
    }
}

fn run_quiet<I, S>(program: &str, args: I) -> Result<()>
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    let mut command = std::process::Command::new(program);
    super::detached::hide_console(&mut command);
    let status = command
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        anyhow::bail!("{program} exited with {status}")
    }
}

fn run_output(program: &str, args: &[&str]) -> Result<Vec<u8>> {
    let out = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()?;
    Ok(out.stdout)
}

fn run_stdin(program: &str, args: &[&str], input: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut child = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    child
        .stdin
        .as_mut()
        .ok_or_else(|| anyhow::anyhow!("no stdin for {program}"))?
        .write_all(input)?;
    let status = child.wait()?;
    if status.success() {
        Ok(())
    } else {
        anyhow::bail!("{program} exited with {status}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schtasks_args_carry_daily_task_and_hidden_launcher() {
        let config = Path::new(r"C:\Users\u & 工具\StateRoot");
        let exe = config.join("stateroot.exe");
        let launcher = config.join(WINDOWS_LAUNCHER);
        let args = schtasks_args(&exe, &launcher);
        let joined = args.join(" ");
        assert!(joined.contains("/create"), "{joined}");
        assert!(joined.contains("/sc daily"), "{joined}");
        assert!(joined.contains(TASK_NAME), "{joined}");
        let action = args.last().unwrap();
        let script_path = action.strip_prefix("wscript.exe //B //nologo \"").unwrap();
        assert_eq!(Path::new(script_path.strip_suffix('"').unwrap()), launcher);
        let script = windows_launcher(&exe, config, &config.join("update-scheduled.log"));
        assert!(script.contains(" self-update >> "));
        assert!(script.contains("env(\"STATEROOT_HOME\")"));
        assert!(script.contains(", 0, true)"));
        let st = args
            .iter()
            .position(|a| a == "/st")
            .and_then(|i| args.get(i + 1))
            .expect("/st");
        let (h, m) = st.split_once(':').expect("HH:MM");
        assert!(h.parse::<u64>().expect("hour") < 24 && m.parse::<u64>().expect("min") < 60);

        #[cfg(windows)]
        {
            let temp = tempfile::tempdir().unwrap();
            let config = temp.path().join("tool & %windir% !scope!");
            std::fs::create_dir(&config).unwrap();
            let launcher = config.join(WINDOWS_LAUNCHER);
            let worker = config.join("fixture.cmd");
            let log = config.join("update-scheduled.log");
            std::fs::write(&worker, "@echo off\r\necho %1\r\nexit /b 7\r\n").unwrap();
            write_windows_launcher(&launcher, &worker, &config, &log).unwrap();
            let status = std::process::Command::new("wscript.exe")
                .args(["//B", "//nologo"])
                .arg(launcher)
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(7));
            assert_eq!(std::fs::read_to_string(log).unwrap().trim(), "self-update");
        }
    }

    #[test]
    fn cron_line_carries_marker_exe_and_log() {
        let line = cron_line(
            Path::new("/home/u/.local/bin/stateroot"),
            Path::new("/home/u/.config/stateroot/update-scheduled.log"),
        );
        assert!(line.contains(CRON_MARKER), "{line}");
        assert!(
            line.contains("\"/home/u/.local/bin/stateroot\" self-update"),
            "{line}"
        );
        assert!(line.contains("update-scheduled.log"), "{line}");
        let time = line.split(' ').take(2).collect::<Vec<_>>();
        assert!(time[0].parse::<u64>().expect("minute") < 60, "{line}");
        assert!(time[1].parse::<u64>().expect("hour") < 24, "{line}");
    }

    #[test]
    fn launchd_plist_is_daily_and_points_at_exe() {
        let plist = launchd_plist(
            Path::new("/Users/u/.local/bin/stateroot"),
            Path::new("/tmp/log"),
        );
        assert!(plist.contains(LAUNCHD_LABEL), "{plist}");
        assert!(
            plist.contains(&format!("<integer>{DAY_SECS}</integer>")),
            "{plist}"
        );
        assert!(plist.contains("/Users/u/.local/bin/stateroot"), "{plist}");
        assert!(plist.contains("<string>self-update</string>"), "{plist}");
    }

    #[test]
    fn fire_time_is_stable_and_bounded() {
        let exe = Path::new("/usr/local/bin/stateroot");
        assert_eq!(fire_time(exe), fire_time(exe));
        let (h, m) = fire_time(exe);
        assert!((9..21).contains(&h), "hour {h}");
        assert!(m < 60, "minute {m}");
    }

    #[test]
    fn schedule_honors_user_opt_out_and_distinguishes_the_rearm_subprocess() {
        let _guard = crate::test_env::env_lock();
        let dir = tempfile::tempdir().unwrap();
        let mut ctx = Ctx {
            cwd: dir.path().to_path_buf(),
            config_dir: dir.path().to_path_buf(),
            config: Default::default(),
        };
        std::env::set_var("STATEROOT_DISABLE_SCHEDULED_UPDATE", "1");
        assert!(skip(&ctx, false));
        assert!(skip(&ctx, true));
        std::env::remove_var("STATEROOT_DISABLE_SCHEDULED_UPDATE");

        std::env::set_var("STATEROOT_NO_AUTO_UPDATE", "1");
        assert!(skip(&ctx, false));
        assert!(!skip(&ctx, true));
        ctx.config.update.enabled = false;
        assert!(skip(&ctx, true));
        std::env::remove_var("STATEROOT_NO_AUTO_UPDATE");
    }

    #[test]
    fn cloud_owned_continuity_blocks_schedule_mutations_for_all_registration_sources() {
        let _guard = crate::test_env::env_lock();
        for (label, registration, heartbeat) in [
            (
                "registration only (heartbeat offline)",
                Some("0.1.10-dev.25+cloud"),
                None,
            ),
            (
                "offline heartbeat marker only",
                None,
                Some("0.1.10-dev.25+cloud"),
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            if let Some(version) = registration {
                std::fs::write(
                    continuity::service_registration_path(dir.path()),
                    serde_json::to_vec_pretty(&serde_json::json!({
                        "schema_version": "stateroot.continuity-registration.v1",
                        "kind": "detached",
                        "installed_at": "2026-01-01T00:00:00Z",
                        "exe": "/cloud/bin/stateroot",
                        "config_home": dir.path().display().to_string(),
                        "build_version": version,
                    }))
                    .unwrap(),
                )
                .unwrap();
            }
            if let Some(version) = heartbeat {
                std::fs::write(
                    continuity::service_heartbeat_path(dir.path()),
                    serde_json::to_vec_pretty(&serde_json::json!({
                        "schema_version": "stateroot.continuity-heartbeat.v1",
                        "pid": u32::MAX - 1,
                        "beat_at": "2020-01-01T00:00:00Z",
                        "version": version,
                        "exe": "/cloud/bin/stateroot",
                        "config_home": dir.path().display().to_string(),
                    }))
                    .unwrap(),
                )
                .unwrap();
            }
            let ctx = Ctx {
                cwd: dir.path().to_path_buf(),
                config_dir: dir.path().to_path_buf(),
                config: Default::default(),
            };
            assert!(
                skip(&ctx, true),
                "{label}: even Windows rearm cannot override"
            );
            let error = register(&ctx).unwrap_err().to_string();
            assert!(
                error.contains("Cloud-owned (+cloud marker)"),
                "{label}: {error}"
            );
            let error = remove(&ctx).unwrap_err().to_string();
            assert!(
                error.contains("Cloud-owned (+cloud marker)"),
                "{label}: {error}"
            );
            let detail = ensure_registered(&ctx)
                .expect("cloud ownership returns an explicit skip result")
                .expect("skip is not an error");
            assert!(
                detail.contains("Cloud-owned (+cloud marker)"),
                "{label}: {detail}"
            );
            assert!(
                status(&ctx).contains("Cloud-owned (+cloud marker)"),
                "{label}"
            );
            assert!(!dir.path().join(WINDOWS_LAUNCHER).exists(), "{label}");
        }

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            continuity::service_registration_path(dir.path()),
            serde_json::to_vec_pretty(&serde_json::json!({
                "schema_version": "stateroot.continuity-registration.v1",
                "kind": "detached",
                "installed_at": "2026-01-01T00:00:00Z",
                "exe": "/cloud/bin/stateroot",
                "config_home": dir.path().display().to_string(),
                "build_version": "0.3.0-dev.366",
            }))
            .unwrap(),
        )
        .unwrap();
        continuity::write_continuity_owner(
            dir.path(),
            &continuity::new_owner_record(
                dir.path(),
                continuity::OWNER_CLOUD,
                continuity::DESIRED_RUNNING,
                Path::new("/cloud/bin/stateroot"),
            ),
        )
        .unwrap();
        let ctx = Ctx {
            cwd: dir.path().to_path_buf(),
            config_dir: dir.path().to_path_buf(),
            config: Default::default(),
        };
        assert!(
            skip(&ctx, true),
            "durable cloud blocks schedule even after marker overwrite"
        );
        let error = register(&ctx).unwrap_err().to_string();
        assert!(error.contains("durable owner record"), "{error}");
        assert!(status(&ctx).contains("durable owner record"));
    }
}
