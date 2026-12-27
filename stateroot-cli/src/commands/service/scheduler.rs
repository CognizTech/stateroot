//! Keep the scheduler's exit status and localized error on setup failures.
use super::{detached, manager_run, schtasks_program, MANAGER_OP_TIMEOUT};
use anyhow::{anyhow, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use std::{
    io::{Read, Seek},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub(super) const REPAIR: &str = "In a regular terminal under the Windows account that owns this installation, run `stateroot service install` and `stateroot service status`. For access denied, ask your administrator to allow a per-user logon task. For temporary coverage, keep `stateroot service run` open in that terminal.";

pub(super) fn run(args: &[&str]) -> Result<()> {
    let program = schtasks_program();
    let mut command = Command::new(program);
    if cfg!(target_os = "linux") {
        command.env_remove("WSL_DISTRO_NAME");
    }
    command.args(args);
    execute(command, MANAGER_OP_TIMEOUT)
        .map_err(|error| anyhow!("schtasks {} failed ({error:#}). {REPAIR}", args[0]))
}

fn execute(mut command: Command, timeout: Duration) -> Result<()> {
    // A pipe could fill and prevent a noisy child from terminating.
    let mut errors = tempfile::tempfile()?;
    detached::hide_console(&mut command);
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(errors.try_clone()?)
        .spawn()
        .context("could not launch scheduler")?;
    let deadline = Instant::now() + timeout;
    let failure = loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                break match status.code() {
                    Some(code) => format!("exit {code}, 0x{:08X}", code as u32),
                    None => status.to_string(),
                }
            }
            Ok(None) if Instant::now() >= deadline => {
                break format!("timeout after {} ms", timeout.as_millis())
            }
            Ok(None) if errors.metadata().is_ok_and(|m| m.len() > 1024 * 1024) => {
                break "stderr exceeded 1 MiB".into()
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(error) => break format!("scheduler wait failed ({error})"),
        }
    };
    let _ = child.kill();
    let _ = child.wait();
    let mut bytes = Vec::new();
    if errors.rewind().is_ok() {
        let _ = errors.take(2048).read_to_end(&mut bytes);
    }
    let detail = decode(&bytes);
    let detail: String = detail
        .chars()
        .filter(|c| !c.is_control() || c.is_whitespace())
        .take(512)
        .collect();
    let detail = detail.split_whitespace().collect::<Vec<_>>().join(" ");
    if detail.is_empty() {
        return Err(anyhow!("{failure}"));
    }
    Err(anyhow!("{failure}, stderr: {detail}"))
}

fn decode(bytes: &[u8]) -> String {
    if let Some(utf16) = bytes.strip_prefix(&[0xff, 0xfe]) {
        let units: Vec<_> = utf16
            .chunks_exact(2)
            .map(|p| u16::from_le_bytes([p[0], p[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.into();
    }
    // schtasks can redirect localized messages in the Windows OEM code page.
    // Pass only base64 data to the decoder, never executable stderr text.
    let script = format!(
        "[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false); [Text.Encoding]::GetEncoding([Globalization.CultureInfo]::CurrentCulture.TextInfo.OEMCodePage).GetString([Convert]::FromBase64String('{}'))",
        STANDARD.encode(bytes)
    );
    manager_run(
        "powershell.exe",
        &["-NoProfile", "-NonInteractive", "-Command", &script],
        true,
    )
    .filter(|run| run.success)
    .map(|run| run.stdout)
    .unwrap_or_else(|| String::from_utf8_lossy(bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scheduler_unicode_diagnostics() {
        let message = "拒绝访问";
        assert_eq!(decode(&super::super::launcher_bytes(message)), message);
        assert_eq!(decode(message.as_bytes()), message);
    }
    #[cfg(windows)]
    #[test]
    fn scheduler_redirects_windows_stderr() {
        let mut command = Command::new("cmd.exe");
        command.args(["/d", "/c", "echo Access denied >&2 & exit /b 5"]);
        let text = execute(command, Duration::from_secs(3))
            .unwrap_err()
            .to_string();
        assert!(
            text.contains("exit 5, 0x00000005") && text.contains("Access denied"),
            "{text}"
        );
    }
    #[cfg(unix)]
    #[test]
    fn scheduler_exit_and_stderr_are_bounded() {
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "printf '拒绝访问\\n%3000sprivate-trailer' x >&2; exit 5",
        ]);
        let text = execute(command, Duration::from_secs(2))
            .unwrap_err()
            .to_string();
        assert!(
            text.contains("exit 5, 0x00000005") && text.contains("拒绝访问"),
            "{text}"
        );
        assert!(!text.contains("private-trailer"));
        assert!(text.chars().count() < 600);
    }
    #[cfg(unix)]
    #[test]
    fn scheduler_timeout_reaps_and_reports() {
        let mut command = Command::new("sleep");
        command.arg("5");
        let text = execute(command, Duration::from_millis(75))
            .unwrap_err()
            .to_string();
        assert!(text.contains("timeout after 75 ms"), "{text}");
    }
}
