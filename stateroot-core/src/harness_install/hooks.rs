//! Tier A lifecycle-hook installers — per-harness native hook configs that
//! call `stateroot hook <event> --harness <id>`.
//!
//! Config shapes extracted from the ai-memory source (`ai-memory/crates/
//! ai-memory-cli/src/commands/render_shared.rs` + `install_hooks.rs`):
//! - claude-code/grok: `settings.json` / `hooks/*.json`, Nested shape
//! - codex: `hooks.json`, Nested shape
//! - gemini-cli: `settings.json`, Nested shape
//! - cursor: `hooks.json`, Flat shape + `version: 1`
//! - kimi-code/kimi: `[[hooks]]` entries in `config.toml`
//! - devin: `hooks.v1.json` (the whole file IS the hooks object)
//! - zero: `hooks.json` exec-form (JSON on stdin)
//! - antigravity: `config/hooks.json` named groups
//! - hermes: `hooks:` block inside `config.yaml` (shell hooks; verified
//!   against `agent/shell_hooks.py` and the official hook docs)
//! - openclaw: generated native plugin under `~/.openclaw/extensions/stateroot`
//!   (real OpenClaw discovery root; typed hooks via `api.on("snake_case", …)`)
//!
//! Merge semantics mirror the MCP registration: read-merge-write with a
//! `.bak` backup; third-party hooks in the same file are preserved and only
//! stateroot-owned entries are replaced.

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use super::paths;
use super::registry::{HarnessQuirk, HookFormat};
use super::{health, io_err, HarnessError};

fn bak_path(path: &Path) -> PathBuf {
    path.with_extension(format!(
        "{}.bak",
        path.extension().and_then(|e| e.to_str()).unwrap_or("json")
    ))
}

fn command_for(quirk: &HarnessQuirk, canonical: &str) -> String {
    let command = paths::hook_command(quirk.id, canonical);
    if !matches!(quirk.id, "claude-code" | "codex") || command.starts_with("stateroot ") {
        return command;
    }
    // These adapters run POSIX shell commands. Use shell builtins only,
    // leaving stdin, stdout and the native hook's exit code untouched.
    let guard = match std::env::consts::OS {
        "linux" => LINUX_GUARD,
        "macos" => MAC_GUARD,
        "windows" if quirk.id == "claude-code" && git_bash_installed() => GIT_GUARD,
        _ => "",
    };
    format!("{guard}{command}")
}

const LINUX_GUARD: &str = "[ ! -x /usr/bin/sw_vers ] && [ ! -x /usr/bin/cygpath.exe ] || exit 0; ";
const MAC_GUARD: &str = "[ -x /usr/bin/sw_vers ] || exit 0; ";
const GIT_GUARD: &str = "[ -x /usr/bin/cygpath.exe ] || exit 0; ";

fn git_bash_installed() -> bool {
    std::env::var_os("CLAUDE_CODE_GIT_BASH_PATH").is_some_and(|p| Path::new(&p).is_file())
        || std::env::var_os("ProgramFiles")
            .is_some_and(|p| Path::new(&p).join("Git/bin/bash.exe").is_file())
}

pub(super) fn unguard(command: &str) -> &str {
    [LINUX_GUARD, MAC_GUARD, GIT_GUARD]
        .iter()
        .find_map(|prefix| command.strip_prefix(prefix))
        .unwrap_or(command)
}

/// Resolve the command the local host can run, separate from ownership
/// (the installer must also recognize inactive registrations).
pub fn active_command(handler: &Value) -> Option<&str> {
    let command = if cfg!(windows) {
        handler
            .get("commandWindows")
            .or_else(|| handler.get("command"))
    } else {
        handler.get("command")
    }?
    .as_str()?;
    if command == ":"
        || command == "exit 0"
        || (!cfg!(windows) && command.starts_with(GIT_GUARD))
        || (!cfg!(target_os = "macos") && command.starts_with(MAC_GUARD))
        || (!cfg!(target_os = "linux") && command.starts_with(LINUX_GUARD))
    {
        return None;
    }
    Some(command)
}

/// Escape a value for a TOML basic (double-quoted) string. Windows hook
/// commands carry verbatim paths like `\\?\C:\Users\…\stateroot.exe` —
/// written raw into `command = "…"` they are invalid escapes (`\C`, `\U`,
/// `\A`, `\P`, `\s`), and the harness's whole config.toml fails to load.
fn toml_basic_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 8);
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// One `[[hooks]]` block, TOML-escaped. Kept separate so tests can drive a
/// Windows-shaped command through it (the real command comes from
/// `hook_command`, which is bare `stateroot` under test binaries).
fn toml_hook_block(harness_event: &str, command: &str) -> String {
    format!(
        "[[hooks]]\nevent = \"{harness_event}\"\ncommand = \"{}\"\n",
        toml_basic_escape(command)
    )
}

// Codex also discovers a Windows profile as project config from WSL.
// Keep the executable in the platform-specific field to avoid double capture.
fn nested_handler(id: &str, command: String, windows: bool) -> Value {
    if id == "codex" && windows {
        json!({"type":"command", "command":":", "commandWindows":command})
    } else if id == "codex" {
        json!({"type":"command", "command":command, "commandWindows":"exit 0"})
    } else {
        json!({"type":"command", "command":command})
    }
}

/// Read the managed Windows form as well as legacy single-command handlers.
pub fn handler_command(handler: &Value) -> Option<&str> {
    let command = handler.get("command")?.as_str()?;
    if command == ":" {
        return handler.get("commandWindows")?.as_str();
    }
    Some(command)
}

fn nested_entries(quirk: &HarnessQuirk) -> Map<String, Value> {
    let mut out = Map::new();
    for (harness_event, canonical) in quirk.event_map {
        out.insert(
            (*harness_event).to_string(),
            json!([{
                "matcher": "",
                "hooks": [nested_handler(quirk.id, command_for(quirk, canonical), cfg!(windows))],
            }]),
        );
    }
    if quirk.id == "claude-code" {
        let command = command_for(quirk, "claude_peer");
        for event in [
            "SessionStart",
            "SessionEnd",
            "Stop",
            "FileChanged",
            "ConfigChange",
            "CwdChanged",
        ] {
            let hook = if matches!(event, "SessionStart" | "SessionEnd" | "CwdChanged") {
                json!({"type":"command", "command":command})
            } else {
                // Claude owns this background process and a code-2 result
                // queues a native system reminder in the same conversation.
                json!({"type":"command", "command":command, "asyncRewake":true, "timeout":604800})
            };
            if let Some(group) = out.get_mut(event) {
                group[0]["hooks"]
                    .as_array_mut()
                    .expect("nested hooks")
                    .push(hook);
            } else {
                // No matcher: FileChanged must accept the session-specific
                // absolute watchPaths returned by the SessionStart handler.
                out.insert(event.into(), json!([{"hooks":[hook]}]));
            }
        }
        // Arm before the first prompt. A fresh editor may never have fired Stop.
        for event in ["SessionStart", "CwdChanged"] {
            out[event][0]["hooks"].as_array_mut().unwrap().push(json!({
                "type":"command", "command":command_for(quirk,"claude_peer_wait"), "asyncRewake":true, "timeout":604800
            }));
        }
        for group in out.values_mut() {
            for hook in group[0]["hooks"].as_array_mut().unwrap() {
                if hook["command"]
                    .as_str()
                    .is_some_and(|cmd| cmd.starts_with(GIT_GUARD))
                {
                    hook["shell"] = json!("bash");
                }
            }
        }
    }
    out
}

fn cursor_hook_timeout(harness_event: &str) -> u32 {
    match harness_event {
        // Window close waits on sessionEnd. Keep this short so a slow
        // filesystem cannot stall Cursor's shutdown dialog for 30s.
        "sessionEnd" => 8,
        // session_start prints the digest first, then federation syncs.
        "sessionStart" => 30,
        _ => 15,
    }
}

fn flat_entries(quirk: &HarnessQuirk) -> Map<String, Value> {
    let mut out = Map::new();
    for (harness_event, canonical) in quirk.event_map {
        out.insert(
            (*harness_event).to_string(),
            json!([{
                "type": "command",
                "command": command_for(quirk, canonical),
                "matcher": "",
                "timeout": cursor_hook_timeout(harness_event),
            }]),
        );
    }
    out
}

/// Copilot timeout policy (PascalCase event keys). Same lessons as Cursor:
/// SessionStart carries the digest (30s); SessionEnd must not stall a window
/// close (8s).
fn copilot_hook_timeout(harness_event: &str) -> u32 {
    match harness_event {
        "SessionEnd" => 8,
        "SessionStart" => 30,
        _ => 15,
    }
}

/// Copilot entries: the documented shape — `type`/`command`/`timeout` only,
/// no `matcher` (the CLI honors it only on filterable events, and an empty
/// pattern there could silently drop the entry).
fn copilot_entries(quirk: &HarnessQuirk) -> Map<String, Value> {
    let mut out = Map::new();
    for (harness_event, canonical) in quirk.event_map {
        out.insert(
            (*harness_event).to_string(),
            json!([{
                "type": "command",
                "command": command_for(quirk, canonical),
                "timeout": copilot_hook_timeout(harness_event),
            }]),
        );
    }
    out
}

/// Command Code timeout policy (PascalCase event keys). SessionStart carries
/// the digest first, then federation syncs; the rest are cheap captures.
fn commandcode_hook_timeout(harness_event: &str) -> u32 {
    match harness_event {
        "SessionStart" => 30,
        _ => 15,
    }
}

/// Command Code entries: nested handler shape with **no `matcher` key**.
/// Command Code's `matcher` never matches on `SessionStart`/`Stop` (a matcher
/// there drops the hook entirely), and an omitted matcher is what matches
/// every tool — so the key is omitted everywhere.
fn commandcode_entries(quirk: &HarnessQuirk) -> Map<String, Value> {
    let mut out = Map::new();
    for (harness_event, canonical) in quirk.event_map {
        out.insert(
            (*harness_event).to_string(),
            json!([{
                "hooks": [{
                    "type": "command",
                    "command": command_for(quirk, canonical),
                    "timeout": commandcode_hook_timeout(harness_event),
                }],
            }]),
        );
    }
    out
}

fn commandcode_mod(home: &Path, install: bool) -> Result<Option<String>, HarnessError> {
    const SOURCE: &str = include_str!("commandcode_peers.ts");
    const MARKER: &str = "// StateRoot managed Command Code peer receiver";
    let path = paths::commandcode_root(home).join("mods/stateroot-peer.ts");
    let existing = match std::fs::read_to_string(&path) {
        Ok(content) if content.lines().next() == Some(MARKER) => Some(content),
        Ok(_) if !install => return Ok(None),
        Ok(_) => {
            return Err(HarnessError::Invalid(format!(
                "existing foreign mod at {} was preserved",
                path.display()
            )));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(io_err(&path)(e)),
    };
    if install {
        let source = SOURCE
            .replace(
                "__STATEROOT_RECEIVER__",
                include_str!("dsh/peer_receiver.mjs"),
            )
            .replace(
                "__STATEROOT_BIN__",
                &serde_json::to_string(&paths::stateroot_binary())?,
            );
        if existing.as_deref() == Some(&source) {
            return Ok(None);
        }
        crate::safe_io::atomic_replace(&path, source.as_bytes()).map_err(io_err(&path))?;
        Ok(Some(format!("peer mod installed → {}", path.display())))
    } else if existing.is_some() {
        std::fs::remove_file(&path).map_err(io_err(&path))?;
        Ok(Some(format!("peer mod removed → {}", path.display())))
    } else {
        Ok(None)
    }
}

/// Install an event-keyed nested entry map into a `settings.json`-style file.
/// `hooks`-wrapped files keep their wrapper; devin's `hooks.v1.json` IS the
/// event map. Foreign hooks (other events, other handlers under our events)
/// are preserved by [`overlay`].
fn install_nested_entries(
    path: &Path,
    ours: &Map<String, Value>,
    buddy: bool,
) -> Result<Vec<String>, HarnessError> {
    let wrap = path.file_name() != Some("hooks.v1.json".as_ref());
    let mut doc = read_json_file(path)?;
    if buddy {
        if buddy_hooks_disabled(&doc) {
            return Ok(vec![
                "hooks disabled in native settings; left unchanged".into()
            ]);
        }
        // Never replace a user's nonstandard hook table with a fresh one.
        if !doc.is_object()
            || ours.keys().any(|event| {
                doc["hooks"]
                    .get(event)
                    .is_some_and(|value| !value.is_array())
            })
        {
            return Err(HarnessError::Invalid(format!(
                "{}: invalid hook settings",
                path.display()
            )));
        }
    }
    if !doc.is_object() {
        doc = json!({});
    }
    backup_once(path)?;
    if wrap {
        let root = doc.as_object_mut().ok_or_else(|| {
            HarnessError::Invalid(format!("{}: not a JSON object", path.display()))
        })?;
        let hooks = root.entry("hooks".to_string()).or_insert_with(|| json!({}));
        let hooks = hooks.as_object_mut().ok_or_else(|| {
            HarnessError::Invalid(format!("{}: `hooks` is not an object", path.display()))
        })?;
        overlay(hooks, ours);
    } else {
        let root = doc.as_object_mut().ok_or_else(|| {
            HarnessError::Invalid(format!("{}: not a JSON object", path.display()))
        })?;
        overlay(root, ours);
    }
    let changed = write_json_if_changed(path, &doc)?;
    Ok(vec![format!(
        "hooks {} → {}",
        if changed {
            "installed"
        } else {
            "already up to date"
        },
        path.display()
    )])
}

/// True when a hook entry (nested or flat) invokes stateroot.
fn is_stateroot_entry(entry: &Value) -> bool {
    let owned =
        |item: &Value| handler_command(item).is_some_and(super::health::is_stateroot_hook_command);
    match entry.get("hooks").and_then(Value::as_array) {
        Some(handlers) => handlers.iter().any(owned),
        None => owned(entry),
    }
}

pub(super) fn buddy_hooks_disabled(doc: &Value) -> bool {
    let disabled = |entry: &Value| entry["enabled"] == false || entry["disabled"] == true;
    doc["disableAllHooks"] == true
        || doc["hooks"] == false
        || doc["hooks"]
            .as_object()
            .into_iter()
            .flat_map(|map| map.values())
            .filter_map(Value::as_array)
            .flatten()
            .any(|entry| {
                (disabled(entry) && is_stateroot_entry(entry))
                    || entry["hooks"].as_array().is_some_and(|handlers| {
                        handlers
                            .iter()
                            .any(|h| disabled(h) && is_stateroot_entry(h))
                    })
            })
}

/// Remove stateroot-owned handlers from inside a nested matcher entry's
/// `hooks` array. Ownership is per handler: a foreign command sharing the
/// matcher survives. Flat entries have no inner array and stay untouched.
fn strip_owned_handlers(entry: &mut Value) {
    if let Some(handlers) = entry.get_mut("hooks").and_then(Value::as_array_mut) {
        handlers.retain(|handler| !is_stateroot_entry(handler));
    }
}

/// True when an event entry should drop after [`strip_owned_handlers`]: a
/// flat stateroot handler, or a nested matcher left with no handlers (purely
/// ours, or emptied by the strip). A matcher still holding a foreign handler
/// is kept — never a substring test against the whole serialized entry.
fn entry_fully_ours_or_empty(entry: &Value) -> bool {
    if let Some(handlers) = entry.get("hooks").and_then(Value::as_array) {
        return handlers.is_empty() || is_stateroot_entry(entry);
    }
    is_stateroot_entry(entry)
}

/// Overlay our entries into an event-keyed hooks object: replace prior
/// stateroot-owned content under each event we own, append ours, keep
/// everything else (including foreign hooks under the same event, and foreign
/// handlers sharing one of our nested tool matchers).
fn overlay(hooks_obj: &mut Map<String, Value>, ours: &Map<String, Value>) {
    for (event, value) in ours {
        let entry = hooks_obj.entry(event.clone()).or_insert_with(|| json!([]));
        if let Some(arr) = entry.as_array_mut() {
            for existing in arr.iter_mut() {
                strip_owned_handlers(existing);
            }
            arr.retain(|existing| !entry_fully_ours_or_empty(existing));
            if let Some(ours_arr) = value.as_array() {
                arr.extend(ours_arr.iter().cloned());
            }
        } else {
            *entry = value.clone();
        }
    }
}

fn read_json_file(path: &Path) -> Result<Value, HarnessError> {
    if !path.is_file() {
        return Ok(json!({}));
    }
    let text = std::fs::read_to_string(path).map_err(io_err(path))?;
    if text.trim().is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_str(&text).map_err(|source| HarnessError::JsonParse {
        path: path.to_path_buf(),
        source,
    })
}

fn backup_once(path: &Path) -> Result<(), HarnessError> {
    if path.is_file() {
        let bak = bak_path(path);
        if !bak.exists() {
            std::fs::copy(path, &bak).map_err(io_err(&bak))?;
        }
    }
    Ok(())
}

/// Write `text` to `path` atomically: tempfile in the same directory, fsync,
/// rename. A crash mid-write leaves the old file intact — a harness config
/// is the user's file, not ours. (Windows rename never replaces: remove the
/// destination first; `backup_once` already holds the previous content.)
fn atomic_write(path: &Path, text: &str) -> Result<(), HarnessError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(io_err(parent))?;
    }
    let tmp = path.with_extension(format!("stateroot-tmp-{}", std::process::id()));
    {
        use std::io::Write as _;
        let mut file = std::fs::File::create(&tmp).map_err(io_err(&tmp))?;
        file.write_all(text.as_bytes()).map_err(io_err(&tmp))?;
        file.sync_all().map_err(io_err(&tmp))?;
    }
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
    std::fs::rename(&tmp, path).map_err(io_err(path))
}

fn write_json_if_changed(path: &Path, doc: &Value) -> Result<bool, HarnessError> {
    let text = format!("{}\n", serde_json::to_string_pretty(doc)?);
    let current = std::fs::read_to_string(path).unwrap_or_default();
    if current == text {
        return Ok(false);
    }
    atomic_write(path, &text).map(|_| true)
}

/// Install one Tier A harness's native hook config. Returns action lines.
pub fn install_hooks(home: &Path, quirk: &HarnessQuirk) -> Result<Vec<String>, HarnessError> {
    let Some(target) = quirk.hooks else {
        return Ok(Vec::new());
    };
    let path = paths::hook_target_path(home, quirk)
        .ok_or_else(|| HarnessError::Invalid(format!("{}: no hook target path", quirk.id)))?;
    match target.format {
        HookFormat::NestedJson => install_nested_entries(
            &path,
            &nested_entries(quirk),
            matches!(quirk.id, "workbuddy" | "codebuddy"),
        ),
        HookFormat::FlatJson => install_flat_style(&path, &flat_entries(quirk)),
        // Same `version` + `hooks` envelope as FlatJson, Copilot entry shape.
        HookFormat::CopilotJson => install_flat_style(&path, &copilot_entries(quirk)),
        // Nested `hooks` object like NestedJson, but matcher-less entries.
        HookFormat::CommandCodeJson => {
            let mut actions = install_nested_entries(&path, &commandcode_entries(quirk), false)?;
            actions.extend(commandcode_mod(home, true)?);
            Ok(actions)
        }
        HookFormat::TomlHooks => install_toml_hooks(&path, quirk),
        HookFormat::ZeroExecJson => install_zero_hooks(&path, quirk),
        HookFormat::NamedGroupsJson => install_named_groups(&path, quirk),
        HookFormat::NativePlugin => install_native_plugin(&path, quirk),
        HookFormat::YamlHooks => install_yaml_hooks(&path, quirk),
        HookFormat::CordisPlugin => super::dsh::install(home, &super::dsh::install_command()),
    }
}

/// True when a hook command string invokes stateroot (any quoting/platform
/// form the YAML shell-hook block may carry). Delegates to the tested health
/// matcher: bare `stateroot`, quoted or absolute paths with spaces, either
/// separator — while a command that merely MENTIONS stateroot stays foreign.
fn is_stateroot_command_str(command: &str) -> bool {
    health::is_stateroot_hook_command(command)
}

/// Quote the binary leg of a `<binary> hook …` command for `shlex.split`
/// (hermes spawns hooks with `shell=False`): a path containing whitespace
/// survives as one argv element only inside double quotes, and a bare
/// Windows backslash path must be quoted too — shlex eats the separators
/// (`C:\Users\…` parses as `C:Users…`). Inside shlex double quotes `\`
/// escapes only `"` and `\`, so backslashes are doubled (`\\?\C:\…` verbatim
/// paths round-trip) and quotes escaped. Bare `stateroot` and clean absolute
/// paths pass through unchanged.
fn yaml_shell_command(command: &str) -> String {
    let Some((binary, rest)) = command.rsplit_once(" hook ") else {
        return command.to_string();
    };
    if binary
        .chars()
        .any(|c| c.is_whitespace() || c == '"' || c == '\\')
    {
        let escaped = binary.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{escaped}\" hook {rest}")
    } else {
        command.to_string()
    }
}

/// Read a YAML config that may legitimately not exist yet. NotFound reads as
/// empty (fresh install); any other read failure is propagated — a config
/// whose bytes cannot be read must never be treated as empty and rewritten,
/// nor falsely reported unchanged.
fn read_yaml_config(path: &Path) -> Result<String, HarnessError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(err) => Err(io_err(path)(err)),
    }
}

/// Hermes YAML shell hooks: one entry list per hermes event under the
/// `hooks:` mapping of `config.yaml`, `{command: "…"}` entries. Foreign
/// events, foreign entries under our events, and reserved sub-sections
/// (`outbound`, `output_spill` — parsed elsewhere by hermes) are preserved
/// verbatim; only stateroot-owned entries under our events are replaced.
/// serde_yaml re-serializes (comments normalized) — the same accepted
/// tradeoff as the YAML MCP writer; the pristine original stays at `.bak`.
fn install_yaml_hooks(path: &Path, quirk: &HarnessQuirk) -> Result<Vec<String>, HarnessError> {
    use serde_yaml::{Mapping, Value as Yaml};
    let text = read_yaml_config(path)?;
    let mut doc: Yaml = if text.trim().is_empty() {
        Yaml::Mapping(Mapping::new())
    } else {
        serde_yaml::from_str(&text).map_err(|source| {
            HarnessError::Invalid(format!(
                "{} is not valid YAML — refusing to modify ({source})",
                path.display()
            ))
        })?
    };
    let root = doc.as_mapping_mut().ok_or_else(|| {
        HarnessError::Invalid(format!(
            "{}: top-level YAML is not a mapping",
            path.display()
        ))
    })?;
    let hooks = root
        .entry(Yaml::String("hooks".to_string()))
        .or_insert_with(|| Yaml::Mapping(Mapping::new()));
    let hooks = hooks.as_mapping_mut().ok_or_else(|| {
        HarnessError::Invalid(format!("{}: `hooks` is not a mapping", path.display()))
    })?;
    for (harness_event, canonical) in quirk.event_map {
        let key = Yaml::String((*harness_event).to_string());
        let entry = hooks
            .entry(key)
            .or_insert_with(|| Yaml::Sequence(Vec::new()));
        let list = entry.as_sequence_mut().ok_or_else(|| {
            HarnessError::Invalid(format!(
                "{}: `hooks.{harness_event}` is not a list",
                path.display()
            ))
        })?;
        list.retain(|item| {
            item.get("command")
                .and_then(|c| c.as_str())
                .map(|command| !is_stateroot_command_str(command))
                .unwrap_or(true)
        });
        let mut ours = Mapping::new();
        ours.insert(
            Yaml::String("command".to_string()),
            Yaml::String(yaml_shell_command(&command_for(quirk, canonical))),
        );
        list.push(Yaml::Mapping(ours));
    }
    let out = serde_yaml::to_string(&doc)
        .map_err(|e| HarnessError::Invalid(format!("YAML serialization failed: {e}")))?;
    if out == text {
        return Ok(vec![format!(
            "hooks already up to date ({})",
            path.display()
        )]);
    }
    backup_once(path)?;
    atomic_write(path, &out)?;
    Ok(vec![
        format!("hooks installed → {}", path.display()),
        // Honest consent surface: hermes itself gates every shell hook behind
        // a first-use prompt per (event, command) pair; unapproved hooks are
        // skipped. The bypasses are the operator's choice — stateroot never
        // sets `hooks_auto_accept` on their behalf.
        "note: hermes asks for one-time consent per shell hook on first use (TTY prompt; `--accept-hooks`, HERMES_ACCEPT_HOOKS=1, or `hooks_auto_accept: true` are the operator's bypasses — stateroot does not set them)".to_string(),
    ])
}

/// Remove stateroot-owned entries from the YAML `hooks:` block. Foreign
/// entries survive verbatim; event lists emptied by the strip are dropped,
/// and a `hooks:` mapping left empty is removed (reserved sub-sections like
/// `outbound` keep it alive). Returns whether the file changed.
fn remove_yaml_hooks_from(path: &Path) -> Result<bool, HarnessError> {
    use serde_yaml::{Mapping, Value as Yaml};
    let text = read_yaml_config(path)?;
    if text.trim().is_empty() {
        return Ok(false);
    }
    let mut doc: Yaml = serde_yaml::from_str(&text).map_err(|source| {
        HarnessError::Invalid(format!(
            "{} is not valid YAML — refusing to modify ({source})",
            path.display()
        ))
    })?;
    let mut changed = false;
    if let Some(hooks) = doc
        .as_mapping_mut()
        .and_then(|root| root.get_mut(Yaml::String("hooks".to_string())))
        .and_then(|hooks| hooks.as_mapping_mut())
    {
        let mut empty_keys = Vec::new();
        for (event, entries) in hooks.iter_mut() {
            let Some(list) = entries.as_sequence_mut() else {
                continue;
            };
            let before = list.len();
            list.retain(|item| {
                item.get("command")
                    .and_then(|c| c.as_str())
                    .map(|command| !is_stateroot_command_str(command))
                    .unwrap_or(true)
            });
            if list.len() != before {
                changed = true;
            }
            if list.is_empty() {
                empty_keys.push(event.clone());
            }
        }
        for key in empty_keys {
            hooks.remove(&key);
        }
    }
    // A `hooks:` mapping left empty by the strip is dropped entirely.
    if let Some(root) = doc.as_mapping_mut() {
        let empty = root
            .get(Yaml::String("hooks".to_string()))
            .and_then(|hooks| hooks.as_mapping())
            .map(Mapping::is_empty)
            .unwrap_or(false);
        if empty {
            root.remove(Yaml::String("hooks".to_string()));
            changed = true;
        }
    }
    if !changed {
        return Ok(false);
    }
    let out = serde_yaml::to_string(&doc)
        .map_err(|e| HarnessError::Invalid(format!("YAML serialization failed: {e}")))?;
    backup_once(path)?;
    atomic_write(path, &out)?;
    Ok(true)
}

/// Shared writer for the `{"version": 1, "hooks": {…}}` envelope (cursor
/// FlatJson, vscode-copilot CopilotJson) — read-merge-write with a `.bak`,
/// foreign entries under the same events preserved.
fn install_flat_style(path: &Path, ours: &Map<String, Value>) -> Result<Vec<String>, HarnessError> {
    let mut doc = read_json_file(path)?;
    if !doc.is_object() {
        doc = json!({});
    }
    backup_once(path)?;
    let root = doc
        .as_object_mut()
        .ok_or_else(|| HarnessError::Invalid(format!("{}: not a JSON object", path.display())))?;
    root.entry("version".to_string()).or_insert(json!(1));
    let hooks = root.entry("hooks".to_string()).or_insert_with(|| json!({}));
    let hooks = hooks.as_object_mut().ok_or_else(|| {
        HarnessError::Invalid(format!("{}: `hooks` is not an object", path.display()))
    })?;
    overlay(hooks, ours);
    let changed = write_json_if_changed(path, &doc)?;
    Ok(vec![format!(
        "hooks {} → {}",
        if changed {
            "installed"
        } else {
            "already up to date"
        },
        path.display()
    )])
}

/// `[[hooks]]` TOML entries: remove prior stateroot-marked blocks, append ours.
fn install_toml_hooks(path: &Path, quirk: &HarnessQuirk) -> Result<Vec<String>, HarnessError> {
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    // Normalize what the strip leaves behind (stray blank lines where our
    // blocks and markers were) so reinstalls converge instead of accruing
    // one newline per run.
    let cleaned = strip_stateroot_toml_hooks(&existing);
    let mut block = String::from(
        "\n# stateroot hooks (managed by `stateroot install` — do not edit by hand)\n",
    );
    for (harness_event, canonical) in quirk.event_map {
        block.push_str(&toml_hook_block(
            harness_event,
            &command_for(quirk, canonical),
        ));
    }
    let mut updated = cleaned.trim_end().to_string();
    if !updated.is_empty() {
        updated.push('\n');
    }
    updated.push_str(&block);

    let mut actions = Vec::new();
    // A broken config breaks the harness's whole session on some harnesses
    // (kimi fails to load config.toml). Our write is textual — appending is
    // safe even into a broken file — but the user must know it's broken.
    if !existing.trim().is_empty() && toml::from_str::<toml::Value>(&existing).is_err() {
        actions.push(format!(
            "warning: {} is not valid TOML — hooks appended textually; fix the syntax error for the harness to load it",
            path.display()
        ));
    }
    if updated == existing {
        actions.push(format!("hooks already up to date ({})", path.display()));
        return Ok(actions);
    }
    backup_once(path)?;
    atomic_write(path, &updated)?;
    actions.push(format!("hooks installed → {}", path.display()));
    Ok(actions)
}

/// Remove `[[hooks]]` blocks whose body mentions `stateroot hook` (idempotent
/// reinstall; foreign hook blocks survive verbatim).
fn strip_stateroot_toml_hooks(text: &str) -> String {
    let mut out = String::new();
    let mut block: Vec<&str> = Vec::new();
    let mut in_hooks_block = false;

    let flush = |block: &[&str], out: &mut String, in_hooks: bool| {
        if in_hooks {
            let body = block.join("\n");
            // Our commands are always quoted, bare or absolute, any platform:
            //   "stateroot hook …"  "/abs/path/stateroot hook …"
            //   "C:\…\stateroot.exe hook …"
            // (The old matcher looked for a bare `command = "stateroot hook`
            // prefix and never matched the absolute-path forms, so every
            // reinstall appended another full set of blocks.)
            let is_ours = body.contains("\"stateroot hook ")
                || body.contains("/stateroot hook ")
                || body.contains("\\stateroot hook ")
                || body.contains("\"stateroot.exe hook ")
                || body.contains("/stateroot.exe hook ")
                || body.contains("\\stateroot.exe hook ");
            if is_ours {
                return; // drop the stateroot-owned block
            }
        }
        for line in block {
            out.push_str(line);
            out.push('\n');
        }
    };

    for line in text.lines() {
        // Drop our orphaned managed-block marker comments wherever they sit.
        if line.trim_start().starts_with("# stateroot hooks") {
            continue;
        }
        let is_array_header = line.trim_start().starts_with("[[");
        if is_array_header {
            flush(&block, &mut out, in_hooks_block);
            block.clear();
            in_hooks_block = line.trim() == "[[hooks]]";
        }
        block.push(line);
    }
    flush(&block, &mut out, in_hooks_block);
    out
}

fn install_zero_hooks(path: &Path, quirk: &HarnessQuirk) -> Result<Vec<String>, HarnessError> {
    let mut doc = read_json_file(path)?;
    if !doc.is_object() {
        doc = json!({});
    }
    let ours: Vec<Value> = quirk
        .event_map
        .iter()
        .map(|(zero_event, canonical)| {
            json!({
                "id": format!("stateroot-{canonical}"),
                "name": format!("stateroot {canonical}"),
                "event": zero_event,
                "command": "stateroot",
                "args": ["hook", canonical, "--harness", quirk.id],
                "enabled": true,
            })
        })
        .collect();
    backup_once(path)?;
    let root = doc
        .as_object_mut()
        .ok_or_else(|| HarnessError::Invalid(format!("{}: not a JSON object", path.display())))?;
    let hooks = root.entry("hooks".to_string()).or_insert_with(|| json!([]));
    let arr = hooks.as_array_mut().ok_or_else(|| {
        HarnessError::Invalid(format!("{}: `hooks` is not an array", path.display()))
    })?;
    arr.retain(|entry| {
        entry
            .get("id")
            .and_then(|v| v.as_str())
            .map(|id| !id.starts_with("stateroot-"))
            .unwrap_or(true)
    });
    arr.extend(ours);
    root.entry("enabled".to_string()).or_insert(json!(true));
    let changed = write_json_if_changed(path, &doc)?;
    Ok(vec![format!(
        "hooks {} → {}",
        if changed {
            "installed"
        } else {
            "already up to date"
        },
        path.display()
    )])
}

fn install_named_groups(path: &Path, quirk: &HarnessQuirk) -> Result<Vec<String>, HarnessError> {
    let mut ours = Map::new();
    for (harness_event, canonical) in quirk.event_map {
        let handler = json!({"type": "command", "command": command_for(quirk, canonical)});
        if matches!(*canonical, "pre_tool_use" | "post_tool_use") {
            // Tool events: nested shape (matcher + hooks array) — the native
            // contract keys matchers off the tool name for Pre/PostToolUse.
            ours.insert(
                (*harness_event).to_string(),
                json!([{ "matcher": "", "hooks": [handler] }]),
            );
        } else {
            // Lifecycle events (SessionStart/PreInvocation/Stop): flat
            // handler list — the native contract ignores matchers there.
            ours.insert((*harness_event).to_string(), json!([handler]));
        }
    }
    let mut doc = read_json_file(path)?;
    if !doc.is_object() {
        doc = json!({});
    }
    backup_once(path)?;
    let root = doc
        .as_object_mut()
        .ok_or_else(|| HarnessError::Invalid(format!("{}: not a JSON object", path.display())))?;
    // Merge into the existing group: other named groups and group-level
    // foreign settings (e.g. a user-toggled `"enabled": false`) survive an
    // install/update verbatim; only stateroot-owned entries under the events
    // we own are replaced.
    let mut group = root
        .get("stateroot")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    overlay(&mut group, &ours);
    root.insert("stateroot".to_string(), Value::Object(group));
    let changed = write_json_if_changed(path, &doc)?;
    Ok(vec![format!(
        "hooks {} → {}",
        if changed {
            "installed"
        } else {
            "already up to date"
        },
        path.display()
    )])
}

/// Remove stateroot-managed hook entries for one harness (full uninstall).
/// Foreign entries survive verbatim in every format. Idempotent; a missing
/// file is a no-op. Sweeps relocated and legacy default hook paths.
pub fn remove_hooks(home: &Path, quirk: &HarnessQuirk) -> Result<Vec<String>, HarnessError> {
    let Some(target) = quirk.hooks else {
        return Ok(Vec::new());
    };
    if target.format == HookFormat::NativePlugin {
        let path = home.join(target.path);
        if path.is_dir() {
            std::fs::remove_dir_all(&path).map_err(io_err(&path))?;
            return Ok(vec![format!("plugin removed → {}", path.display())]);
        }
        return Ok(Vec::new());
    }
    if target.format == HookFormat::CordisPlugin {
        return super::dsh::uninstall(home);
    }
    let mut actions = Vec::new();
    if target.format == HookFormat::CommandCodeJson {
        actions.extend(commandcode_mod(home, false)?);
    }
    for path in paths::hook_target_candidates(home, quirk) {
        if !path.is_file() {
            continue;
        }
        let changed = match target.format {
            HookFormat::TomlHooks => {
                let existing = std::fs::read_to_string(&path).unwrap_or_default();
                let stripped = strip_stateroot_toml_hooks(&existing);
                if stripped != existing {
                    backup_once(&path)?;
                    atomic_write(&path, &stripped)?;
                    true
                } else {
                    false
                }
            }
            HookFormat::ZeroExecJson => {
                let mut doc = read_json_file(&path)?;
                let mut changed = false;
                if let Some(arr) = doc.get_mut("hooks").and_then(Value::as_array_mut) {
                    let before = arr.len();
                    arr.retain(|entry| {
                        entry
                            .get("id")
                            .and_then(|v| v.as_str())
                            .map(|id| !id.starts_with("stateroot-"))
                            .unwrap_or(true)
                    });
                    changed = arr.len() != before;
                }
                if changed {
                    backup_once(&path)?;
                    let _ = write_json_if_changed(&path, &doc)?;
                }
                changed
            }
            HookFormat::YamlHooks => remove_yaml_hooks_from(&path)?,
            HookFormat::NamedGroupsJson => {
                let mut doc = read_json_file(&path)?;
                let mut changed = false;
                // Strip stateroot-owned handlers inside our named group only;
                // foreign groups, foreign events under our group, and
                // group-level settings survive an uninstall verbatim.
                // Ownership is per handler: a nested tool matcher loses only
                // our handlers and survives while a foreign command shares
                // it. The group key itself is dropped once no handler arrays
                // remain (a bare `enabled` toggle with zero hooks is our
                // debris).
                let remove_group =
                    if let Some(group) = doc.get_mut("stateroot").and_then(Value::as_object_mut) {
                        let before = group.clone();
                        let mut empty_events = Vec::new();
                        for (event, value) in group.iter_mut() {
                            if let Some(arr) = value.as_array_mut() {
                                for entry in arr.iter_mut() {
                                    strip_owned_handlers(entry);
                                }
                                arr.retain(|entry| !entry_fully_ours_or_empty(entry));
                                if arr.is_empty() {
                                    empty_events.push(event.clone());
                                }
                            }
                        }
                        for event in empty_events {
                            group.remove(&event);
                        }
                        if *group != before {
                            changed = true;
                        }
                        !group
                            .values()
                            .any(|value| value.as_array().is_some_and(|arr| !arr.is_empty()))
                    } else {
                        false
                    };
                if remove_group {
                    if let Some(root) = doc.as_object_mut() {
                        root.remove("stateroot");
                        changed = true;
                    }
                }
                if changed {
                    backup_once(&path)?;
                    let _ = write_json_if_changed(&path, &doc)?;
                }
                changed
            }
            // NestedJson + FlatJson share the "hooks object of arrays" shape.
            _ => {
                let mut doc = read_json_file(&path)?;
                let wrap = path.file_name() != Some("hooks.v1.json".as_ref());
                let mut changed = false;
                let target_obj = if matches!(target.format, HookFormat::FlatJson) || wrap {
                    doc.get_mut("hooks")
                } else {
                    Some(&mut doc)
                };
                if let Some(Value::Object(map)) = target_obj {
                    let before = map.clone();
                    let mut empty_keys = Vec::new();
                    for (key, value) in map.iter_mut() {
                        if let Some(arr) = value.as_array_mut() {
                            for entry in arr.iter_mut() {
                                strip_owned_handlers(entry);
                            }
                            arr.retain(|entry| !entry_fully_ours_or_empty(entry));
                            if arr.is_empty() {
                                empty_keys.push(key.clone());
                            }
                        }
                    }
                    for key in empty_keys {
                        map.remove(&key);
                    }
                    if *map != before {
                        changed = true;
                    }
                }
                if changed {
                    backup_once(&path)?;
                    let _ = write_json_if_changed(&path, &doc)?;
                }
                changed
            }
        };
        if changed {
            actions.push(format!("hooks removed → {}", path.display()));
        }
    }
    Ok(actions)
}

fn install_native_plugin(dir: &Path, _quirk: &HarnessQuirk) -> Result<Vec<String>, HarnessError> {
    // Real OpenClaw plugin contract (verified against openclaw/src/plugins/
    // and docs/plugins/manifest.md):
    // - Discovery root: ~/.openclaw/extensions/<id>/ (NOT plugins/)
    // - openclaw.plugin.json: required `id` + `configSchema` (no `entry` field)
    // - package.json: `openclaw.extensions: ["./index.ts"]`
    // - Module must export `register(api)` (or default with register)
    // - Hooks: api.on("snake_case_name", handler) — camelCase invented
    //   names (sessionStart, postToolUse, …) are NOT valid
    // - Context injection: only before_prompt_build / before_agent_start
    //   (session_start is void). Identity rides user_prompt_submit stdout.
    let package_json = json!({
        "name": "@stateroot/openclaw-plugin",
        "version": env!("CARGO_PKG_VERSION"),
        "private": true,
        "type": "module",
        "openclaw": {
            "extensions": ["./index.ts"]
        }
    });
    let manifest_json = json!({
        "id": "stateroot",
        "name": "StateRoot",
        "description": "StateRoot lifecycle hooks (resume, capture, checkpoint)",
        "version": env!("CARGO_PKG_VERSION"),
        // The plugin keeps no per-turn in-memory state: every hook is an
        // independent child-process call. A reload can hand over mid-turn.
        "reload": { "turnHandover": true },
        "configSchema": {
            "type": "object",
            "additionalProperties": false,
            "properties": {}
        }
    });
    // Plain register export — avoids depending on openclaw/plugin-sdk at
    // load time (gateway resolves the module; side-effect execFile hooks
    // need no SDK types). Managed marker kept for idempotent reinstall.
    let index_ts_template = r#"// Auto-generated by `stateroot install` — edit by re-running, not by hand.
// stateroot managed — OpenClaw typed lifecycle hooks (api.on).
// Discovery: ~/.openclaw/extensions/stateroot (NOT plugins/).
// Context injection: before_prompt_build prepends `stateroot hook user_prompt_submit`
// stdout (digest). Every hook carries the working directory and session key so
// StateRoot resolves the same context the agent is running in and dedupes
// delivery per conversation.
// @ts-nocheck
import { execFile } from "node:child_process";

const STATEROOT_BIN = __STATEROOT_BIN__;

const HOOK_TIMEOUT_MS = 85000;
const FIELD_LIMIT = 16000;

type Dict = Record<string, unknown>;

function clip(value: unknown, limit = FIELD_LIMIT): unknown {
  if (typeof value === "string") {
    return value.length > limit
      ? `${value.slice(0, limit)}…[truncated ${value.length - limit} chars]`
      : value;
  }
  return value;
}

function pick(event: unknown, keys: string[], limit = FIELD_LIMIT): Dict {
  const out: Dict = {};
  if (!event || typeof event !== "object") return out;
  for (const key of keys) {
    const value = (event as Dict)[key];
    if (value !== undefined) out[key] = clip(value, limit);
  }
  return out;
}

function str(value: unknown): string | undefined {
  return typeof value === "string" && value.trim() ? value.trim() : undefined;
}

function own(source: unknown, key: string): string | undefined {
  if (!source || typeof source !== "object") return undefined;
  return str((source as Dict)[key]);
}

// Honor the host's project directory when it supplies one; otherwise keep
// the launch cwd. A general-purpose agent is not presumed to live in a
// coding project: outside one, StateRoot delivers identity only and captures
// nothing, by design. Never substitute an unrelated agent workspace.
function workspaceFor(api: any, ctx: any, event: any): string | undefined {
  const direct =
    own(ctx, "workspaceDir") ??
    own(ctx, "workspace") ??
    own(event, "workspaceDir") ??
    own(event, "workspace") ??
    own(event, "cwd");
  if (direct) return direct;
  try {
    return process.cwd();
  } catch (err) {
    api?.logger?.warn?.(`stateroot: launch cwd unavailable: ${String(err)}`);
  }
  return undefined;
}

function envelope(api: any, ctx: any, event: any, extra: Dict = {}): Dict {
  const payload: Dict = { ...extra };
  const cwd = workspaceFor(api, ctx, event);
  if (cwd) payload.cwd = cwd;
  const sessionId =
    own(ctx, "sessionKey") ??
    own(event, "sessionKey") ??
    own(ctx, "sessionId") ??
    own(event, "sessionId") ??
    own(event, "session_id");
  if (sessionId) payload.session_id = sessionId;
  const nativeId = own(ctx, "sessionId") ?? own(event, "sessionId") ?? own(event, "session_id");
  if (nativeId) payload.native_session_id = nativeId;
  const agentId = own(ctx, "agentId") ?? own(event, "agentId");
  if (agentId) payload.agent_id = agentId;
  const runId = own(ctx, "runId") ?? own(event, "runId");
  if (runId) payload.run_id = runId;
  return payload;
}

function lastAssistantText(event: any): string | undefined {
  const messages = Array.isArray(event?.messages) ? event.messages : [];
  for (let i = messages.length - 1; i >= 0; i -= 1) {
    const message = messages[i];
    if (!message || typeof message !== "object") continue;
    if (message.role !== "assistant") continue;
    const content = message.content;
    if (typeof content === "string" && content.trim()) return content;
    if (Array.isArray(content)) {
      const text = content
        .filter((block: any) => block && block.type === "text" && typeof block.text === "string")
        .map((block: any) => block.text)
        .join("\n")
        .trim();
      if (text) return text;
    }
  }
  return undefined;
}

function fireAsync(api: any, name: string, payload: Dict): Promise<string> {
  return new Promise((resolve) => {
    try {
      const child = execFile(
        STATEROOT_BIN,
        ["hook", name, "--harness", "openclaw"],
        { timeout: HOOK_TIMEOUT_MS, maxBuffer: 32 * 1024 * 1024, encoding: "utf8" },
        (_err, stdout) => {
          resolve(typeof stdout === "string" ? stdout : String(stdout ?? ""));
        },
      );
      child.stdin?.write(JSON.stringify(payload ?? {}));
      child.stdin?.end();
    } catch {
      resolve("");
    }
  });
}

function fire(api: any, name: string, payload: Dict): void {
  void fireAsync(api, name, payload);
}

const plugin = {
  id: "stateroot",
  name: "StateRoot",
  description: "StateRoot lifecycle hooks (resume, capture, checkpoint)",
  register(api: any) {
    api.on("session_start", (event: any, ctx: any) => {
      fire(api, "session_start", envelope(api, ctx, event, pick(event, ["resumedFrom"], 500)));
    });
    api.on("session_end", (event: any, ctx: any) => {
      fire(api, "session_end", envelope(api, ctx, event, pick(event, ["reason"], 200)));
    });
    api.on(
      "after_tool_call",
      (event: any, ctx: any) => {
        const error = str(event?.error);
        const kind = error ? "tool_failure" : "post_tool_use";
        const payload = envelope(
          api,
          ctx,
          event,
          pick(event, ["toolName", "tool_name", "toolCallId", "error", "durationMs", "toolKind"]),
        );
        const params = event?.params ?? event?.toolInput;
        if (params !== undefined) payload.params = clip(params);
        const result = event?.result;
        const content = Array.isArray(result?.content) ? result.content : [];
        const receipts = [result, result?.stdout, result?.output, ...content.map((part: any) => part?.text)]
          .filter((text: unknown): text is string => typeof text === "string")
          .flatMap((text: string) => text.split("\n"))
          .filter((line: string) => {
            const text = line.trimStart();
            return text.startsWith("StateRoot delegation receipt: ") || text.startsWith('"launch_receipt":');
          });
        if (receipts.length) payload.tool_response = receipts;
        fire(api, kind, payload);
      },
      { timeoutMs: 30000 },
    );
    api.on(
      "before_compaction",
      (event: any, ctx: any) => {
        fire(api, "pre_compact", envelope(api, ctx, event, pick(event, ["reason"], 200)));
      },
      { timeoutMs: 60000 },
    );
    api.on(
      "after_compaction",
      (event: any, ctx: any) => {
        fire(api, "post_compaction", envelope(api, ctx, event, pick(event, ["compactedCount"], 200)));
      },
      { timeoutMs: 60000 },
    );
    api.on(
      "agent_end",
      (event: any, ctx: any) => {
        const payload = envelope(
          api,
          ctx,
          event,
          pick(event, ["success", "ok", "error", "durationMs", "runId"], 4000),
        );
        const last = lastAssistantText(event);
        if (last) payload.last_assistant = clip(last, 4000);
        fire(api, "stop", payload);
      },
      { timeoutMs: 60000 },
    );
    api.on("subagent_spawned", (event: any, ctx: any) => {
      fire(
        api,
        "subagent_start",
        envelope(
          api,
          ctx,
          event,
          pick(event, ["childSessionKey", "targetSessionKey", "agentId", "label", "kind"], 500),
        ),
      );
    });
    api.on("subagent_ended", (event: any, ctx: any) => {
      fire(
        api,
        "subagent_stop",
        envelope(
          api,
          ctx,
          event,
          pick(event, ["targetSessionKey", "targetKind", "reason", "outcome", "error"], 500),
        ),
      );
    });
    // Pull the digest into the prompt. The host default budget is 15s; the
    // registration and operator config both raise it because a large project
    // legitimately needs longer for the first delivery.
    api.on(
      "before_prompt_build",
      async (event: any, ctx: any) => {
        const payload = envelope(api, ctx, event, {
          ...pick(event, ["currentUserMessage", "currentUserMessageId"], 8000),
          prompt: clip(event?.prompt, 8000) as string,
        });
        const stdout = await fireAsync(api, "user_prompt_submit", payload);
        const digest = (stdout || "").trim();
        if (!digest) return;
        return { prependContext: digest };
      },
      { timeoutMs: 90000 },
    );
  },
};

export default plugin;
"#;
    let index_ts = index_ts_template.replace(
        "__STATEROOT_BIN__",
        &serde_json::to_string(&crate::harness_install::paths::stateroot_binary())?,
    );
    let files = [
        (
            "package.json",
            format!("{}\n", serde_json::to_string_pretty(&package_json)?),
        ),
        (
            "openclaw.plugin.json",
            format!("{}\n", serde_json::to_string_pretty(&manifest_json)?),
        ),
        ("index.ts", index_ts.to_string()),
    ];
    let mut actions = Vec::new();
    for (name, content) in &files {
        let path = dir.join(name);
        let current = std::fs::read_to_string(&path).unwrap_or_default();
        if &current == content {
            continue;
        }
        std::fs::create_dir_all(dir).map_err(io_err(dir))?;
        atomic_write(&path, content)?;
        actions.push(format!("plugin file → {}", path.display()));
    }
    if actions.is_empty() {
        actions.push(format!("plugin already up to date ({})", dir.display()));
    }

    // Enable in ~/.openclaw/openclaw.json → plugins.entries.stateroot.
    // Global extensions are enabled-by-default unless deny/allowlist, but
    // explicit enable matches `openclaw plugins install` and survives
    // allowlists. Parent of extensions/stateroot is ~/.openclaw.
    if let Some(openclaw_home) = dir.parent().and_then(|p| p.parent()) {
        match enable_openclaw_plugin_entry(openclaw_home) {
            Ok(Some(msg)) => actions.push(msg),
            Ok(None) => {}
            Err(err) => actions.push(format!(
                "note: could not enable plugins.entries.stateroot in openclaw.json ({err}) — enable manually or run `openclaw plugins install --link {}`",
                dir.display()
            )),
        }
    }

    // Migrate note if legacy debris exists at plugins/stateroot.
    if let Some(openclaw_home) = dir.parent().and_then(|p| p.parent()) {
        let legacy = openclaw_home.join("plugins/stateroot");
        if legacy.is_dir() && legacy != dir {
            actions.push(format!(
                "note: legacy debris at {} is invisible to OpenClaw — safe to delete after verifying the extensions/ install",
                legacy.display()
            ));
        }
    }

    actions.push(
        "note: restart the OpenClaw gateway after install (`openclaw gateway restart`)".to_string(),
    );
    Ok(actions)
}

/// Merge the StateRoot plugin entry into `openclaw.json`.
///
/// A non-bundled plugin is inert without `hooks.allowConversationAccess`, and
/// the host's 15s `before_prompt_build` default is shorter than a first
/// delivery on a large project. Both belong to installation, not to a user's
/// memory. Existing user values are preserved (a missing key is added; an
/// explicit longer timeout is left alone). Writes `.bak` on first change.
fn enable_openclaw_plugin_entry(openclaw_home: &Path) -> Result<Option<String>, HarnessError> {
    let path = openclaw_home.join("openclaw.json");
    if !path.is_file() {
        return Ok(Some(format!(
            "note: {} missing — plugin files written; run openclaw onboard / enable plugins.entries.stateroot after config exists",
            path.display()
        )));
    }
    let raw = std::fs::read_to_string(&path).map_err(io_err(&path))?;
    let mut root: Value = serde_json::from_str(&raw)
        .map_err(|e| HarnessError::Invalid(format!("{}: {e}", path.display())))?;
    let obj = root.as_object_mut().ok_or_else(|| {
        HarnessError::Invalid(format!("{}: root must be an object", path.display()))
    })?;
    let plugins = obj.entry("plugins").or_insert_with(|| json!({}));
    let plugins_obj = plugins.as_object_mut().ok_or_else(|| {
        HarnessError::Invalid(format!("{}: plugins must be an object", path.display()))
    })?;
    let entries = plugins_obj.entry("entries").or_insert_with(|| json!({}));
    let entries_obj = entries.as_object_mut().ok_or_else(|| {
        HarnessError::Invalid(format!(
            "{}: plugins.entries must be an object",
            path.display()
        ))
    })?;

    let entry = entries_obj
        .entry("stateroot".to_string())
        .or_insert_with(|| json!({}));
    let entry_obj = entry.as_object_mut().ok_or_else(|| {
        HarnessError::Invalid(format!(
            "{}: plugins.entries.stateroot must be an object",
            path.display()
        ))
    })?;

    let mut changed: Vec<String> = Vec::new();
    if entry_obj.get("enabled").and_then(Value::as_bool) != Some(true) {
        entry_obj.insert("enabled".into(), json!(true));
        changed.push("enabled".to_string());
    }

    let hooks = entry_obj
        .entry("hooks".to_string())
        .or_insert_with(|| json!({}));
    let hooks_obj = hooks.as_object_mut().ok_or_else(|| {
        HarnessError::Invalid(format!(
            "{}: plugins.entries.stateroot.hooks must be an object",
            path.display()
        ))
    })?;
    if hooks_obj
        .get("allowConversationAccess")
        .and_then(Value::as_bool)
        != Some(true)
    {
        hooks_obj.insert("allowConversationAccess".into(), json!(true));
        changed.push("hooks.allowConversationAccess".to_string());
    }
    let timeouts = hooks_obj
        .entry("timeouts".to_string())
        .or_insert_with(|| json!({}));
    let timeout_obj = timeouts.as_object_mut().ok_or_else(|| {
        HarnessError::Invalid(format!(
            "{}: plugins.entries.stateroot.hooks.timeouts must be an object",
            path.display()
        ))
    })?;
    // First deliveries legitimately take longer than the host defaults on
    // large checkouts; a missing operator budget is added, an explicit one is
    // respected.
    for (event, budget) in [
        ("before_prompt_build", 90_000u64),
        ("agent_end", 60_000),
        ("before_compaction", 60_000),
    ] {
        if timeout_obj.get(event).and_then(Value::as_u64).is_none() {
            timeout_obj.insert(event.to_string(), json!(budget));
            changed.push(format!("hooks.timeouts.{event}"));
        }
    }

    if changed.is_empty() {
        return Ok(None);
    }

    let bak = bak_path(&path);
    if !bak.exists() {
        std::fs::copy(&path, &bak).map_err(io_err(&bak))?;
    }
    let pretty = format!(
        "{}
",
        serde_json::to_string_pretty(&root)?
    );
    atomic_write(&path, &pretty)?;
    Ok(Some(format!(
        "enabled plugins.entries.stateroot ({}) in {}",
        changed.join(", "),
        path.display()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness_install::registry::quirk;

    #[test]
    fn codex_windows_handler_avoids_a_second_invocation_in_wsl() {
        let command = r#""C:/User Name/stateroot.exe" hook pre_tool_use --harness codex"#;
        let handler = nested_handler("codex", command.to_owned(), true);
        assert_eq!(handler["command"], ":");
        assert_eq!(handler["commandWindows"], command);
        assert_eq!(handler_command(&handler), Some(command));
        let old = nested_handler("codex", command.to_owned(), false);
        assert_eq!(old["command"], command);
        assert_eq!(old["commandWindows"], "exit 0");
        assert_eq!(active_command(&old).is_some(), !cfg!(windows));
        assert_eq!(active_command(&handler).is_some(), cfg!(windows));
        for (guard, active) in [
            (MAC_GUARD, cfg!(target_os = "macos")),
            (LINUX_GUARD, cfg!(target_os = "linux")),
            (GIT_GUARD, cfg!(windows)),
        ] {
            let guarded = json!({"command": format!("{guard}{command}")});
            assert_eq!(active_command(&guarded).is_some(), active);
            assert_eq!(
                health::binary_of_command(handler_command(&guarded).unwrap()),
                health::binary_of_command(command)
            );
        }
        let foreign = json!({"type":"command","command":":","commandWindows":"other.exe"});
        let mut group = json!({"hooks":[old,foreign.clone(),handler]});
        strip_owned_handlers(&mut group);
        assert_eq!(group["hooks"], json!([foreign]));
    }

    #[test]
    fn cursor_session_end_timeout_is_shorter_than_session_start() {
        assert_eq!(cursor_hook_timeout("sessionEnd"), 8);
        assert_eq!(cursor_hook_timeout("sessionStart"), 30);
        let q = quirk("cursor").expect("cursor");
        let entries = flat_entries(q);
        assert_eq!(entries["sessionEnd"][0]["timeout"], 8);
        assert_eq!(entries["sessionStart"][0]["timeout"], 30);
    }

    #[test]
    fn flat_overlay_replaces_windows_exe_entries_without_duplicates() {
        let command = r"\\?\C:\Users\alice\AppData\Local\Programs\StateRoot\stateroot.exe hook session_end --harness cursor";
        let mut hooks = Map::from_iter([(
            "sessionEnd".to_string(),
            json!([
                {"type": "command", "command": command, "matcher": "", "timeout": 30},
                {"type": "command", "command": command, "matcher": "", "timeout": 30},
                {"type": "command", "command": "foreign-hook", "matcher": ""}
            ]),
        )]);
        let ours = Map::from_iter([(
            "sessionEnd".to_string(),
            json!([{
                "type": "command",
                "command": command,
                "matcher": "",
                "timeout": 30
            }]),
        )]);

        overlay(&mut hooks, &ours);

        let entries = hooks["sessionEnd"].as_array().expect("entries");
        assert_eq!(entries.len(), 2, "one foreign and one StateRoot entry");
        assert_eq!(
            entries
                .iter()
                .filter(|entry| is_stateroot_entry(entry))
                .count(),
            1
        );
    }

    #[test]
    fn openclaw_plugin_targets_workspace_and_session() {
        let home = tempfile::tempdir().expect("home");
        let q = quirk("openclaw").expect("openclaw");
        install_hooks(home.path(), q).expect("install");
        let src =
            std::fs::read_to_string(home.path().join(".openclaw/extensions/stateroot/index.ts"))
                .expect("index.ts");
        // The plugin must state the working directory explicitly instead of
        // relying on an implicit process cwd it does not control.
        assert!(src.contains("process.cwd()"));
        assert!(src.contains("payload.cwd = cwd"));
        // A session key is what makes delivery per-conversation instead of a
        // single workspace-wide slot shared by every chat.
        assert!(src.contains("payload.session_id = sessionId"));
        assert!(src.contains("ctx.sessionKey") || src.contains("sessionKey"));
        assert!(src.contains("fireAsync(api, \"user_prompt_submit\""));
        assert!(src.contains("prependContext"));
        assert!(src.contains("before_prompt_build"));
        // Real lifecycle coverage, not just a session-start stub.
        assert!(src.contains("after_compaction"));
        assert!(src.contains("subagent_ended"));
        assert!(src.contains("tool_failure"));
        // Budgets: the host default (15s) is shorter than a first delivery.
        assert!(src.contains("const STATEROOT_BIN ="));
        assert!(src.contains("export default plugin"));
        assert!(src.contains("HOOK_TIMEOUT_MS = 85000"));
        assert!(src.contains("timeoutMs: 90000"));
    }

    #[test]
    fn openclaw_config_merge_adds_permissions_and_budgets() {
        let home = tempfile::tempdir().expect("home");
        let state = home.path().join(".openclaw");
        std::fs::create_dir_all(&state).expect("state dir");
        std::fs::write(
            state.join("openclaw.json"),
            r#"{"plugins":{"entries":{"other":{"enabled":true}},"allow":["other"]}}"#,
        )
        .expect("config");

        let msg = enable_openclaw_plugin_entry(&state)
            .expect("merge")
            .expect("changed");
        assert!(msg.contains("allowConversationAccess"), "{msg}");
        let doc: Value = serde_json::from_str(
            &std::fs::read_to_string(state.join("openclaw.json")).expect("read"),
        )
        .expect("json");
        let entry = &doc["plugins"]["entries"]["stateroot"];
        assert_eq!(entry["enabled"], json!(true));
        assert_eq!(entry["hooks"]["allowConversationAccess"], json!(true));
        assert_eq!(
            entry["hooks"]["timeouts"]["before_prompt_build"],
            json!(90_000)
        );
        assert_eq!(entry["hooks"]["timeouts"]["agent_end"], json!(60_000));
        // Foreign plugins and the allow list survive the merge.
        assert_eq!(doc["plugins"]["entries"]["other"]["enabled"], json!(true));
        assert_eq!(doc["plugins"]["allow"], json!(["other"]));
        // Idempotent: the second run has nothing to change.
        assert!(enable_openclaw_plugin_entry(&state)
            .expect("merge")
            .is_none());
    }

    #[test]
    fn toml_strip_removes_absolute_path_blocks_markers_and_keeps_foreign() {
        // The live bug: installs wrote absolute-path commands the strip
        // matcher never recognized, so every re-arm appended a full set
        // (152 `[[hooks]]` blocks on the dogfood box).
        let mut text = String::from("[model]\nname = \"k2\"\n\n[[hooks]]\nevent = \"PreToolUse\"\ncommand = \"node /home/u/foreign.mjs\"\n");
        for _ in 0..3 {
            text.push_str(
                "\n# stateroot hooks (managed by `stateroot install` — do not edit by hand)\n",
            );
            for event in ["SessionStart", "UserPromptSubmit"] {
                text.push_str(&format!(
                    "[[hooks]]\nevent = \"{event}\"\ncommand = \"/home/ubuntu/.local/bin/stateroot hook {} --harness kimi-code\"\n",
                    event.to_lowercase()
                ));
            }
        }
        // Also a bare-form block and a windows-form block.
        text.push_str(
            "[[hooks]]\nevent = \"Stop\"\ncommand = \"stateroot hook stop --harness kimi-code\"\n",
        );
        text.push_str("[[hooks]]\nevent = \"Stop\"\ncommand = \"C:\\\\bin\\\\stateroot.exe hook stop --harness kimi-code\"\n");

        let cleaned = strip_stateroot_toml_hooks(&text);
        assert!(
            cleaned.contains("node /home/u/foreign.mjs"),
            "foreign hook survives: {cleaned}"
        );
        assert!(cleaned.contains("[model]"), "config survives: {cleaned}");
        assert!(
            !cleaned.contains("stateroot hook"),
            "all absolute/bare stateroot blocks dropped: {cleaned}"
        );
        assert!(
            !cleaned.contains("stateroot.exe hook"),
            "windows-form block dropped: {cleaned}"
        );
        assert!(
            !cleaned.contains("# stateroot hooks"),
            "orphan markers dropped: {cleaned}"
        );
        assert_eq!(
            cleaned.matches("[[hooks]]").count(),
            1,
            "only the foreign block remains: {cleaned}"
        );
    }

    #[test]
    fn toml_install_is_idempotent() {
        let home = tempfile::tempdir().expect("home");
        let q = quirk("kimi-code").expect("kimi-code");
        let first = install_hooks(home.path(), q).expect("first install");
        assert!(first.iter().any(|m| m.contains("hooks installed")));
        let second = install_hooks(home.path(), q).expect("second install");
        assert!(
            second.iter().any(|m| m.contains("already up to date")),
            "reinstall must be a no-op: {second:?}"
        );
        let text =
            std::fs::read_to_string(home.path().join(".kimi-code/config.toml")).expect("cfg");
        assert_eq!(
            text.matches("[[hooks]]").count(),
            q.event_map.len(),
            "exactly one set of hook blocks: {text}"
        );
    }

    #[test]
    fn toml_hooks_escape_windows_verbatim_paths() {
        let command = "\\\\?\\C:\\Users\\usama\\AppData\\Local\\Programs\\StateRoot\\stateroot.exe hook session_start --harness kimi";
        let block = toml_hook_block("session_start", command);
        let parsed: toml::Value = toml::from_str(&block).expect("hook block parses as TOML");
        let written = parsed["hooks"][0]["command"]
            .as_str()
            .expect("command is a string");
        assert_eq!(written, command, "the path round-trips exactly");
    }

    #[test]
    fn copilot_hooks_file_shape_idempotency_and_backup() {
        let home = tempfile::tempdir().expect("home");
        let q = quirk("vscode-copilot").expect("vscode-copilot");
        let first = install_hooks(home.path(), q).expect("first install");
        assert!(
            first.iter().any(|m| m.contains("hooks installed")),
            "{first:?}"
        );

        let path = home.path().join(".copilot/hooks/stateroot.json");
        let text = std::fs::read_to_string(&path).expect("hooks file");
        let doc: serde_json::Value = serde_json::from_str(&text).expect("json");
        assert_eq!(doc["version"], json!(1));
        let hooks = doc["hooks"].as_object().expect("hooks object");
        let expected: [(&str, &str); 6] = [
            ("SessionStart", "session_start"),
            ("UserPromptSubmit", "user_prompt_submit"),
            ("PostToolUse", "post_tool_use"),
            ("PreCompact", "pre_compact"),
            ("Stop", "stop"),
            ("SessionEnd", "session_end"),
        ];
        assert_eq!(hooks.len(), expected.len(), "exactly our events: {text}");
        for (event, canonical) in expected {
            let arr = hooks
                .get(event)
                .and_then(|v| v.as_array())
                .unwrap_or_else(|| panic!("missing {event}"));
            assert_eq!(arr.len(), 1, "{event}");
            let entry = &arr[0];
            assert_eq!(entry["type"], json!("command"), "{event}");
            let cmd = entry["command"].as_str().unwrap_or("");
            assert!(
                cmd.contains(&format!("stateroot hook {canonical} ")),
                "{event}: {cmd}"
            );
            assert!(cmd.ends_with("--harness vscode-copilot"), "{event}: {cmd}");
            assert!(
                entry.get("matcher").is_none(),
                "{event} must not carry matcher"
            );
        }
        // SessionStart carries the digest; SessionEnd never stalls a close.
        assert_eq!(hooks["SessionStart"][0]["timeout"], json!(30));
        assert_eq!(hooks["SessionEnd"][0]["timeout"], json!(8));

        // Idempotent.
        let second = install_hooks(home.path(), q).expect("second install");
        assert!(
            second.iter().any(|m| m.contains("already up to date")),
            "{second:?}"
        );

        // A hand edit is backed up before being replaced.
        std::fs::write(&path, "{\"version\":1,\"hooks\":{}}\n").expect("hand edit");
        install_hooks(home.path(), q).expect("third install");
        assert!(
            home.path()
                .join(".copilot/hooks/stateroot.json.bak")
                .is_file(),
            "hand-edited file backed up"
        );

        // A foreign neighbor hook file is never touched.
        let foreign = home.path().join(".copilot/hooks/foreign.json");
        let foreign_body = "{\"version\":1,\"hooks\":{\"SessionStart\":[]}}\n";
        std::fs::write(&foreign, foreign_body).expect("foreign");
        install_hooks(home.path(), q).expect("fourth install");
        assert_eq!(
            std::fs::read_to_string(&foreign).expect("foreign read"),
            foreign_body
        );
    }

    fn hermes_yaml(home: &Path) -> String {
        std::fs::read_to_string(home.join(".hermes/config.yaml")).expect("config.yaml")
    }

    #[test]
    fn yaml_hooks_install_merges_and_preserves_foreign_config() {
        let home = tempfile::tempdir().expect("home");
        let dir = home.path().join(".hermes");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            dir.join("config.yaml"),
            concat!(
                "model: anthropic/claude-sonnet-4.6\n",
                "mcp_servers:\n",
                "  stateroot:\n",
                "    command: stateroot\n",
                "    args: [mcp-stdio]\n",
                "hooks:\n",
                "  pre_llm_call:\n",
                "    - command: ~/.hermes/agent-hooks/foreign.sh\n",
                "  outbound:\n",
                "    - name: ci\n",
                "      url: https://ci.example/hook\n",
                "      events: [on_session_end]\n",
            ),
        )
        .expect("seed config");
        let q = quirk("hermes").expect("hermes");

        let first = install_hooks(home.path(), q).expect("first install");
        assert!(
            first.iter().any(|m| m.contains("hooks installed")),
            "{first:?}"
        );
        // Consent guidance is honest: stateroot never sets hooks_auto_accept.
        assert!(first.iter().any(|m| m.contains("consent")), "{first:?}");

        let text = hermes_yaml(home.path());
        let doc: serde_yaml::Value = serde_yaml::from_str(&text).expect("valid yaml");
        // Foreign settings survive.
        assert_eq!(
            doc.get("model").and_then(|m| m.as_str()),
            Some("anthropic/claude-sonnet-4.6")
        );
        assert!(doc["mcp_servers"]["stateroot"]["command"]
            .as_str()
            .is_some());
        // Reserved sub-section survives untouched.
        assert_eq!(
            doc["hooks"]["outbound"][0]["name"].as_str(),
            Some("ci"),
            "outbound preserved: {text}"
        );
        // Every mapped event carries exactly one stateroot entry, and the
        // foreign entry under the same event survives.
        for (event, canonical) in q.event_map {
            let entries = doc["hooks"][event]
                .as_sequence()
                .unwrap_or_else(|| panic!("missing hooks.{event}: {text}"));
            let stateroot_entries: Vec<_> = entries
                .iter()
                .filter(|entry| {
                    entry
                        .get("command")
                        .and_then(|c| c.as_str())
                        .map(is_stateroot_command_str)
                        .unwrap_or(false)
                })
                .collect();
            assert_eq!(stateroot_entries.len(), 1, "{event}: {text}");
            let command = stateroot_entries[0]["command"].as_str().expect("command");
            assert!(
                command.contains(&format!("hook {canonical} --harness hermes")),
                "{event}: {command}"
            );
            // Observer entries carry no matcher/timeout/fail_closed keys.
            assert_eq!(stateroot_entries[0].as_mapping().expect("map").len(), 1);
        }
        let pre_llm = doc["hooks"]["pre_llm_call"].as_sequence().expect("pre_llm");
        assert!(
            pre_llm
                .iter()
                .any(|entry| entry["command"].as_str() == Some("~/.hermes/agent-hooks/foreign.sh")),
            "foreign entry under our event preserved: {text}"
        );
        // on_session_reset is never installed (its session_id is the new session).
        assert!(doc["hooks"].get("on_session_reset").is_none(), "{text}");

        // Replay is a no-op with no duplicate entries.
        let second = install_hooks(home.path(), q).expect("second install");
        assert!(
            second.iter().any(|m| m.contains("already up to date")),
            "{second:?}"
        );
        let replayed = hermes_yaml(home.path());
        let count = replayed.matches("--harness hermes").count();
        assert_eq!(count, q.event_map.len(), "no duplicates: {replayed}");

        // First modification produced a pristine backup of the seeded file.
        let bak = std::fs::read_to_string(dir.join("config.yaml.bak")).expect("bak");
        assert!(bak.contains("foreign.sh"), "pristine backup: {bak}");
        assert!(!bak.contains("--harness hermes"), "pristine backup: {bak}");
    }

    #[test]
    fn yaml_hooks_uninstall_strips_only_stateroot_entries() {
        let home = tempfile::tempdir().expect("home");
        let q = quirk("hermes").expect("hermes");
        install_hooks(home.path(), q).expect("install");
        // Add foreign entries after install: one under OUR event (same-list
        // neighbor) and one under an event we never install.
        let mut doc: serde_yaml::Value =
            serde_yaml::from_str(&hermes_yaml(home.path())).expect("valid yaml");
        let mut foreign = serde_yaml::Mapping::new();
        foreign.insert(
            serde_yaml::Value::String("command".to_string()),
            serde_yaml::Value::String("/opt/foreign/hook.sh".to_string()),
        );
        doc["hooks"]["on_session_start"]
            .as_sequence_mut()
            .expect("list")
            .insert(0, serde_yaml::Value::Mapping(foreign.clone()));
        doc["hooks"]["pre_verify"] =
            serde_yaml::Value::Sequence(vec![serde_yaml::Value::Mapping(foreign)]);
        std::fs::write(
            home.path().join(".hermes/config.yaml"),
            serde_yaml::to_string(&doc).expect("serialize"),
        )
        .expect("foreign edit");

        let actions = remove_hooks(home.path(), q).expect("uninstall");
        assert!(
            actions.iter().any(|m| m.contains("hooks removed")),
            "{actions:?}"
        );
        let doc: serde_yaml::Value =
            serde_yaml::from_str(&hermes_yaml(home.path())).expect("valid yaml");
        let hooks = doc["hooks"].as_mapping().expect("hooks mapping");
        assert!(
            !hooks
                .values()
                .filter_map(|entries| entries.as_sequence())
                .flatten()
                .any(|entry| {
                    entry
                        .get("command")
                        .and_then(|c| c.as_str())
                        .map(is_stateroot_command_str)
                        .unwrap_or(false)
                }),
            "no stateroot entries remain"
        );
        // The foreign neighbor under our event survives; emptied event lists
        // were dropped; the event we never installed survives whole.
        assert_eq!(
            hooks["on_session_start"][0]["command"].as_str(),
            Some("/opt/foreign/hook.sh")
        );
        assert_eq!(
            hooks["pre_verify"][0]["command"].as_str(),
            Some("/opt/foreign/hook.sh")
        );
        assert!(
            hooks
                .keys()
                .all(|k| k.as_str() == Some("on_session_start") || k.as_str() == Some("pre_verify")),
            "emptied lists dropped: {hooks:?}"
        );

        // Second uninstall is a no-op; missing file is a no-op.
        assert!(remove_hooks(home.path(), q)
            .expect("second uninstall")
            .is_empty());
        std::fs::remove_file(home.path().join(".hermes/config.yaml")).expect("rm");
        assert!(remove_hooks(home.path(), q)
            .expect("missing file")
            .is_empty());
    }

    #[test]
    fn yaml_hooks_uninstall_drops_emptied_hooks_key() {
        let home = tempfile::tempdir().expect("home");
        let q = quirk("hermes").expect("hermes");
        install_hooks(home.path(), q).expect("install");
        remove_hooks(home.path(), q).expect("uninstall");
        let text = hermes_yaml(home.path());
        let doc: serde_yaml::Value = serde_yaml::from_str(&text).expect("valid yaml");
        assert!(
            doc.get("hooks").is_none(),
            "empty hooks map removed: {text}"
        );
    }

    #[test]
    fn yaml_hooks_refuse_to_clobber_invalid_config() {
        let home = tempfile::tempdir().expect("home");
        let dir = home.path().join(".hermes");
        std::fs::create_dir_all(&dir).expect("mkdir");
        let broken = "hooks: [not, a, mapping\n  unbalanced";
        std::fs::write(dir.join("config.yaml"), broken).expect("broken");
        let q = quirk("hermes").expect("hermes");
        let err = install_hooks(home.path(), q).expect_err("must fail");
        assert!(err.to_string().contains("not valid YAML"), "{err}");
        assert_eq!(
            std::fs::read_to_string(dir.join("config.yaml")).expect("read"),
            broken,
            "broken file untouched"
        );
        // A mapping-shaped but non-list event is diagnosed, not clobbered.
        std::fs::write(dir.join("config.yaml"), "hooks:\n  pre_llm_call: nope\n").expect("seed");
        let err = install_hooks(home.path(), q).expect_err("must fail");
        assert!(err.to_string().contains("is not a list"), "{err}");
    }

    #[test]
    fn yaml_shell_command_quotes_whitespace_paths_only() {
        assert_eq!(
            yaml_shell_command("stateroot hook stop --harness hermes"),
            "stateroot hook stop --harness hermes"
        );
        assert_eq!(
            yaml_shell_command("/home/alice/.local/bin/stateroot hook stop --harness hermes"),
            "/home/alice/.local/bin/stateroot hook stop --harness hermes"
        );
        let spaced =
            yaml_shell_command("/home/alice/my bin/stateroot hook session_start --harness hermes");
        assert_eq!(
            spaced,
            "\"/home/alice/my bin/stateroot\" hook session_start --harness hermes"
        );
        // The health matcher reads the quoted form back as a stateroot binary.
        assert!(crate::harness_install::health::is_stateroot_hook_command(
            &spaced
        ));
        // Windows verbatim paths quote and round-trip through the matcher too
        // (backslashes doubled so shlex hands the original path back).
        let windows = yaml_shell_command(
            "C:\\Users\\alice\\StateRoot App\\stateroot.exe hook stop --harness hermes",
        );
        assert_eq!(
            windows,
            "\"C:\\\\Users\\\\alice\\\\StateRoot App\\\\stateroot.exe\" hook stop --harness hermes"
        );
        assert!(crate::harness_install::health::is_stateroot_hook_command(
            &windows
        ));
    }

    #[test]
    fn yaml_shell_command_quotes_bare_backslash_paths_for_shlex() {
        // Parser fixture only: proves the emitted string survives hermes'
        // `shlex.split` (shell=False) grammar — NOT proof of native Windows
        // execution. Bare Windows paths carry no whitespace, but shlex would
        // eat the separators, so the binary leg must be quoted too. Inside
        // shlex double quotes `\` escapes only `"` and `\`, so the emitter
        // doubles backslashes and the original path reads back exactly.
        let win =
            yaml_shell_command("C:\\Users\\alice\\bin\\stateroot.exe hook stop --harness hermes");
        assert_eq!(
            win,
            "\"C:\\\\Users\\\\alice\\\\bin\\\\stateroot.exe\" hook stop --harness hermes"
        );
        assert!(crate::harness_install::health::is_stateroot_hook_command(
            &win
        ));
        // Verbatim canonical paths (`\\?\C:\…`) round-trip: the doubled
        // leading pair is what shlex hands back as `\\?\`.
        let verbatim =
            yaml_shell_command("\\\\?\\C:\\Users\\alice\\stateroot.exe hook stop --harness hermes");
        assert_eq!(
            verbatim,
            "\"\\\\\\\\?\\\\C:\\\\Users\\\\alice\\\\stateroot.exe\" hook stop --harness hermes"
        );
        assert!(crate::harness_install::health::is_stateroot_hook_command(
            &verbatim
        ));
        // Bare invocation and clean absolute paths stay unquoted.
        assert_eq!(
            yaml_shell_command("stateroot hook stop --harness hermes"),
            "stateroot hook stop --harness hermes"
        );
        assert_eq!(
            yaml_shell_command("/opt/stateroot/bin/stateroot hook stop --harness hermes"),
            "/opt/stateroot/bin/stateroot hook stop --harness hermes"
        );
    }

    #[test]
    fn yaml_hooks_replay_and_uninstall_recognize_quoted_and_keep_mention() {
        let home = tempfile::tempdir().expect("home");
        let dir = home.path().join(".hermes");
        std::fs::create_dir_all(&dir).expect("mkdir");
        // Quoted executable paths exactly as the installer emits them (spaced
        // Unix path, backslash Windows path), plus a FOREIGN command that
        // merely mentions stateroot — it must never be treated as ours.
        std::fs::write(
            dir.join("config.yaml"),
            concat!(
                "model: gpt-4\n",
                "hooks:\n",
                "  on_session_start:\n",
                "    - command: '\"/opt/my bin/stateroot\" hook session_start --harness hermes'\n",
                "  on_session_end:\n",
                "    - command: '\"C:\\Users\\alice\\bin\\stateroot.exe\" hook session_end --harness hermes'\n",
                "  pre_llm_call:\n",
                "    - command: echo stateroot hook stop --harness hermes >> /tmp/stateroot-hooks.log\n",
            ),
        )
        .expect("seed");
        let q = quirk("hermes").expect("hermes");

        install_hooks(home.path(), q).expect("install");
        let text = hermes_yaml(home.path());
        let doc: serde_yaml::Value = serde_yaml::from_str(&text).expect("valid yaml");
        // Quoted predecessors are REPLACED, not duplicated: exactly one
        // stateroot entry per mapped event.
        for (event, _) in q.event_map {
            let entries = doc["hooks"][event]
                .as_sequence()
                .unwrap_or_else(|| panic!("missing hooks.{event}: {text}"));
            let ours = entries
                .iter()
                .filter(|entry| {
                    entry
                        .get("command")
                        .and_then(|c| c.as_str())
                        .map(crate::harness_install::health::is_stateroot_hook_command)
                        .unwrap_or(false)
                })
                .count();
            assert_eq!(
                ours, 1,
                "{event}: quoted entry replaced, not duplicated: {text}"
            );
        }
        // The foreign mention survives install.
        let mention = "echo stateroot hook stop --harness hermes >> /tmp/stateroot-hooks.log";
        let pre_llm = doc["hooks"]["pre_llm_call"]
            .as_sequence()
            .expect("pre_llm_call");
        assert!(
            pre_llm
                .iter()
                .any(|e| e["command"].as_str() == Some(mention)),
            "foreign command that mentions stateroot survives install: {text}"
        );

        // Replay converges: still one entry per event.
        let second = install_hooks(home.path(), q).expect("replay");
        assert!(
            second.iter().any(|m| m.contains("already up to date")),
            "{second:?}"
        );

        // Uninstall strips ours INCLUDING the quoted forms and keeps the
        // foreign mention.
        remove_hooks(home.path(), q).expect("uninstall");
        let text = hermes_yaml(home.path());
        let doc: serde_yaml::Value = serde_yaml::from_str(&text).expect("valid yaml");
        let hooks = doc["hooks"].as_mapping().expect("hooks mapping");
        assert!(
            !hooks
                .values()
                .filter_map(|entries| entries.as_sequence())
                .flatten()
                .any(|entry| {
                    entry
                        .get("command")
                        .and_then(|c| c.as_str())
                        .map(crate::harness_install::health::is_stateroot_hook_command)
                        .unwrap_or(false)
                }),
            "quoted stateroot entries stripped: {text}"
        );
        let pre_llm = hooks["pre_llm_call"].as_sequence().expect("pre_llm_call");
        assert_eq!(pre_llm.len(), 1, "{text}");
        assert_eq!(pre_llm[0]["command"].as_str(), Some(mention), "{text}");
    }

    #[test]
    fn yaml_hooks_propagate_read_errors_instead_of_clobbering() {
        // A config whose bytes cannot be read (here: invalid UTF-8) is NOT an
        // empty config. Install must fail and leave the bytes alone; remove
        // must fail instead of reporting "unchanged".
        let home = tempfile::tempdir().expect("home");
        let dir = home.path().join(".hermes");
        std::fs::create_dir_all(&dir).expect("mkdir");
        let config = dir.join("config.yaml");
        let bytes = b"model: \xFF\xFE not utf8\n";
        std::fs::write(&config, bytes).expect("seed");
        let q = quirk("hermes").expect("hermes");

        let err = install_hooks(home.path(), q).expect_err("read error must propagate");
        assert!(
            matches!(err, HarnessError::Io { .. }),
            "io error, not silent clobber: {err}"
        );
        assert_eq!(
            std::fs::read(&config).expect("read"),
            bytes,
            "unreadable config bytes untouched"
        );

        let err = remove_yaml_hooks_from(&config).expect_err("read error must propagate");
        assert!(
            matches!(err, HarnessError::Io { .. }),
            "io error, not falsely unchanged: {err}"
        );
        assert_eq!(
            std::fs::read(&config).expect("read"),
            bytes,
            "unreadable config bytes untouched"
        );
    }

    #[test]
    fn named_groups_install_native_shapes_and_preserve_foreign_content() {
        let home = tempfile::tempdir().expect("home");
        let q = quirk("antigravity").expect("antigravity");
        let dir = home.path().join(".gemini/config");
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("hooks.json");
        let seed = json!({
            "my-linter-hook": {
                "PostToolUse": [{
                    "matcher": "run_command",
                    "hooks": [{"type": "command", "command": "./lint.sh"}]
                }]
            },
            "stateroot": {
                "enabled": false,
                "CustomEvent": [{"type": "command", "command": "./mine.sh"}],
                "Stop": [{"type": "command", "command": "stateroot hook stop --harness antigravity"}]
            }
        });
        std::fs::write(
            &path,
            format!("{}\n", serde_json::to_string_pretty(&seed).unwrap()),
        )
        .expect("seed");

        let first = install_hooks(home.path(), q).expect("install");
        assert!(
            first.iter().any(|m| m.contains("hooks installed")),
            "{first:?}"
        );
        let text = std::fs::read_to_string(&path).expect("read");
        let doc: serde_json::Value = serde_json::from_str(&text).expect("json");

        // The foreign group is preserved verbatim.
        assert_eq!(doc["my-linter-hook"], seed["my-linter-hook"]);
        let group = doc["stateroot"].as_object().expect("group object");
        // Group-level foreign settings (a user toggle) and foreign events
        // inside our group survive an install/update.
        assert_eq!(group["enabled"], json!(false));
        assert_eq!(group["CustomEvent"], seed["stateroot"]["CustomEvent"]);

        // Native shapes: tool events nested (matcher + hooks array),
        // lifecycle events flat handler lists (matcher ignored there).
        for event in ["PreToolUse", "PostToolUse"] {
            let arr = group[event].as_array().unwrap_or_else(|| panic!("{event}"));
            assert_eq!(arr.len(), 1, "{event}");
            assert_eq!(arr[0]["matcher"], json!(""), "{event}");
            let handlers = arr[0]["hooks"].as_array().expect("handlers");
            assert_eq!(handlers.len(), 1, "{event}");
            assert_eq!(handlers[0]["type"], json!("command"), "{event}");
        }
        for event in ["SessionStart", "PreInvocation", "Stop"] {
            let arr = group[event].as_array().unwrap_or_else(|| panic!("{event}"));
            assert_eq!(arr.len(), 1, "{event}");
            assert_eq!(arr[0]["type"], json!("command"), "{event}");
            assert!(arr[0].get("matcher").is_none(), "{event} flat handler");
            assert!(arr[0].get("hooks").is_none(), "{event} flat handler");
        }
        // Both lifecycle registrations invoke the canonical session_start;
        // hook.rs tells them apart by the payload's invocationNum.
        for event in ["SessionStart", "PreInvocation"] {
            let command = group[event][0]["command"].as_str().expect("command");
            assert!(
                command.contains("stateroot hook session_start "),
                "{event}: {command}"
            );
            assert!(
                command.ends_with("--harness antigravity"),
                "{event}: {command}"
            );
        }
        // Health extraction reads the same commands through both shapes.
        let commands = crate::harness_install::health::extract_hook_commands(
            &path,
            HookFormat::NamedGroupsJson,
        );
        assert_eq!(commands.len(), 5, "{commands:?}");

        // Reinstall is a no-op (foreign content included in the merge).
        let second = install_hooks(home.path(), q).expect("reinstall");
        assert!(
            second.iter().any(|m| m.contains("already up to date")),
            "{second:?}"
        );
        let again: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        assert_eq!(again["stateroot"]["enabled"], json!(false));
    }

    #[test]
    fn named_groups_remove_strips_only_stateroot_entries() {
        let home = tempfile::tempdir().expect("home");
        let q = quirk("antigravity").expect("antigravity");
        install_hooks(home.path(), q).expect("install");
        let path = home.path().join(".gemini/config/hooks.json");
        let mut doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        // Foreign content: a neighbor group, a foreign event under our group,
        // and a group-level toggle.
        doc["foreign-hooks"] = json!({
            "SessionStart": [{"type": "command", "command": "./init.sh"}]
        });
        doc["stateroot"]["CustomEvent"] = json!([{"type": "command", "command": "./mine.sh"}]);
        doc["stateroot"]["enabled"] = json!(false);
        std::fs::write(&path, serde_json::to_string_pretty(&doc).unwrap()).expect("write");

        let actions = remove_hooks(home.path(), q).expect("remove");
        assert!(
            actions.iter().any(|m| m.contains("hooks removed")),
            "{actions:?}"
        );
        let after: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        // Foreign group untouched.
        assert_eq!(
            after["foreign-hooks"],
            json!({"SessionStart": [{"type": "command", "command": "./init.sh"}]})
        );
        // Our group survives because a foreign event remains — with the
        // group-level toggle preserved; every stateroot event is gone.
        let group = after["stateroot"].as_object().expect("group kept");
        assert_eq!(group["enabled"], json!(false));
        assert_eq!(
            group["CustomEvent"],
            json!([{"type": "command", "command": "./mine.sh"}])
        );
        for event in [
            "SessionStart",
            "PreInvocation",
            "PreToolUse",
            "PostToolUse",
            "Stop",
        ] {
            assert!(group.get(event).is_none(), "{event} stripped: {group:?}");
        }

        // When nothing foreign remains, the group itself is dropped.
        let actions = remove_hooks(home.path(), q).expect("second remove is a no-op");
        assert!(actions.is_empty(), "{actions:?}");
        let ours_only = json!({
            "foreign-hooks": after["foreign-hooks"].clone(),
            "stateroot": {
                "enabled": false,
                "Stop": [{"type": "command", "command": "stateroot hook stop --harness antigravity"}]
            }
        });
        std::fs::write(&path, serde_json::to_string_pretty(&ours_only).unwrap()).expect("write");
        remove_hooks(home.path(), q).expect("remove");
        let after: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        assert!(
            after.get("stateroot").is_none(),
            "bare toggle with zero hooks is our debris: {after:?}"
        );
        assert!(after.get("foreign-hooks").is_some());
    }

    #[test]
    fn named_groups_install_preserves_foreign_handlers_inside_owned_events() {
        // Same-event foreign content: a foreign flat handler inside the
        // stateroot group's Stop array, and a tool matcher whose hooks array
        // mixes our command with a foreign command. Install/update must
        // replace only the owned handlers — never drop the foreign ones.
        let home = tempfile::tempdir().expect("home");
        let q = quirk("antigravity").expect("antigravity");
        let dir = home.path().join(".gemini/config");
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("hooks.json");
        let foreign_stop = json!({"type": "command", "command": "./user-stop.sh", "timeout": 5});
        let foreign_lint = json!({"type": "command", "command": "./user-lint.sh"});
        let seed = json!({
            "stateroot": {
                "enabled": false,
                "Stop": [
                    foreign_stop.clone(),
                    {"type": "command", "command": "stateroot hook stop --harness antigravity"}
                ],
                "PostToolUse": [{
                    "matcher": "run_command",
                    "hooks": [
                        {"type": "command", "command": "stateroot hook post_tool_use --harness antigravity"},
                        foreign_lint.clone()
                    ]
                }]
            }
        });
        std::fs::write(
            &path,
            format!("{}\n", serde_json::to_string_pretty(&seed).unwrap()),
        )
        .expect("seed");

        install_hooks(home.path(), q).expect("install");
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        let group = doc["stateroot"].as_object().expect("group object");
        assert_eq!(group["enabled"], json!(false), "group toggle preserved");

        // The foreign Stop handler survives verbatim next to our fresh one.
        let stop = group["Stop"].as_array().expect("Stop array");
        assert!(
            stop.contains(&foreign_stop),
            "foreign Stop handler preserved byte-for-byte: {stop:?}"
        );
        assert!(
            stop.iter().any(is_stateroot_entry),
            "our Stop handler installed: {stop:?}"
        );

        // The mixed matcher survives with its foreign handler; our handler
        // lives in our own matcher entry, not duplicated inside the user's.
        let post = group["PostToolUse"].as_array().expect("PostToolUse array");
        let user_matcher = json!({
            "matcher": "run_command",
            "hooks": [foreign_lint.clone()]
        });
        assert!(
            post.contains(&user_matcher),
            "user matcher keeps its foreign handler: {post:?}"
        );
        let ours: Vec<&Value> = post
            .iter()
            .filter(|entry| is_stateroot_entry(entry))
            .collect();
        assert_eq!(ours.len(), 1, "exactly one owned matcher: {post:?}");
        let our_handlers = ours[0]["hooks"].as_array().expect("our handlers");
        assert_eq!(our_handlers.len(), 1, "no duplication: {our_handlers:?}");

        // Repeated install is a byte-stable no-op: foreign content included.
        let second = install_hooks(home.path(), q).expect("reinstall");
        assert!(
            second.iter().any(|m| m.contains("already up to date")),
            "{second:?}"
        );
        let again: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        assert_eq!(again, doc, "reinstall is idempotent");
    }

    #[test]
    fn named_groups_remove_preserves_foreign_handlers_inside_owned_events() {
        // Uninstall strips only the owned handlers: a foreign handler sharing
        // our event survives, and a tool matcher mixing our command with a
        // foreign command loses only ours — the matcher itself stays.
        let home = tempfile::tempdir().expect("home");
        let q = quirk("antigravity").expect("antigravity");
        install_hooks(home.path(), q).expect("install");
        let path = home.path().join(".gemini/config/hooks.json");
        let mut doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        let foreign_stop = json!({"type": "command", "command": "./user-stop.sh", "timeout": 5});
        let foreign_lint = json!({"type": "command", "command": "./user-lint.sh"});
        doc["stateroot"]["Stop"]
            .as_array_mut()
            .expect("Stop array")
            .push(foreign_stop.clone());
        doc["stateroot"]["PostToolUse"] = json!([{
            "matcher": "run_command",
            "hooks": [
                {"type": "command", "command": "stateroot hook post_tool_use --harness antigravity"},
                foreign_lint.clone()
            ]
        }]);
        std::fs::write(&path, serde_json::to_string_pretty(&doc).unwrap()).expect("write");

        remove_hooks(home.path(), q).expect("remove");
        let after: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        let group = after["stateroot"]
            .as_object()
            .expect("group kept: foreign handlers remain");
        // Our Stop handler is gone; the foreign one is byte-identical.
        let stop = group["Stop"].as_array().expect("Stop survives");
        assert_eq!(stop.len(), 1, "{stop:?}");
        assert_eq!(stop[0], foreign_stop);
        // The mixed matcher kept its foreign handler and lost only ours.
        let post = group["PostToolUse"]
            .as_array()
            .expect("PostToolUse survives");
        assert_eq!(
            post.as_slice(),
            &[json!({
                "matcher": "run_command",
                "hooks": [foreign_lint]
            })],
            "{post:?}"
        );
        // Fully-owned events are gone entirely.
        for event in ["SessionStart", "PreInvocation", "PreToolUse"] {
            assert!(group.get(event).is_none(), "{event} stripped: {group:?}");
        }

        // Second remove is a no-op — nothing owned remains.
        let actions = remove_hooks(home.path(), q).expect("second remove");
        assert!(actions.is_empty(), "{actions:?}");
    }

    #[test]
    fn claude_settings_json_installs_full_event_set() {
        let home = tempfile::tempdir().expect("home");
        let q = quirk("claude-code").expect("claude-code");
        install_hooks(home.path(), q).expect("install");
        let path = home.path().join(".claude/settings.json");
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        let hooks = doc["hooks"].as_object().expect("hooks object");
        // Every mapped event is installed exactly once, including the native
        // failure and post-compaction events (9 -> 11).
        for (native, canonical) in q.event_map {
            let entries = hooks[*native]
                .as_array()
                .unwrap_or_else(|| panic!("Claude event {native} missing from settings.json"));
            assert_eq!(entries.len(), 1, "{native}: exactly one stateroot handler");
            let command = entries[0]["hooks"][0]["command"]
                .as_str()
                .expect("command string");
            assert!(
                command.contains(&format!("hook {canonical} --harness claude-code")),
                "{native}: command must route {canonical} to the claude-code adapter: {command}"
            );
            assert_eq!(entries[0]["matcher"], "", "{native}: nested matcher shape");
        }
        assert_eq!(hooks.len(), q.event_map.len() + 3);
        for event in ["Stop", "FileChanged", "ConfigChange"] {
            let handler = hooks[event][0]["hooks"].as_array().unwrap().last().unwrap();
            assert_eq!(handler["asyncRewake"], true);
            assert!(handler["command"]
                .as_str()
                .unwrap()
                .contains("hook claude_peer "));
        }
        for event in ["SessionStart", "CwdChanged"] {
            let handlers = hooks[event][0]["hooks"].as_array().unwrap();
            assert_eq!(
                handlers
                    .iter()
                    .filter(|h| h["asyncRewake"] == true
                        && h["command"]
                            .as_str()
                            .unwrap()
                            .contains("hook claude_peer_wait "))
                    .count(),
                1
            );
        }
        // Reinstall is byte-identical (idempotent).
        install_hooks(home.path(), q).expect("second install");
        let after: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        assert_eq!(doc, after, "second install is byte-identical");
    }

    #[test]
    fn grok_event_set_is_pinned_independently_of_claude() {
        let grok = quirk("grok").expect("grok");
        let claude = quirk("claude-code").expect("claude-code");
        assert_eq!(grok.event_map.len(), 9);
        assert!(
            !grok.event_map.iter().any(|(_, c)| *c == "tool_failure"),
            "Grok must not silently inherit Claude's failure event"
        );
        assert_eq!(claude.event_map.len(), 12);
    }

    #[test]
    fn codebuddy_settings_json_install_is_nested_shaped_and_idempotent() {
        let home = tempfile::tempdir().expect("home");
        let q = quirk("codebuddy").expect("codebuddy");
        install_hooks(home.path(), q).expect("install");
        let path = home.path().join(".codebuddy/settings.json");
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        let hooks = doc["hooks"].as_object().expect("hooks object");
        for event in [
            "SessionStart",
            "SessionEnd",
            "UserPromptSubmit",
            "PreToolUse",
            "PostToolUse",
            "PostToolUseFailure",
            "PreCompact",
            "PostCompact",
            "Stop",
            "SubagentStart",
            "SubagentStop",
        ] {
            let entries = hooks[event]
                .as_array()
                .unwrap_or_else(|| panic!("CodeBuddy event {event} missing from settings.json"));
            assert_eq!(entries.len(), 1, "{event}: exactly one stateroot handler");
            let command = entries[0]["hooks"][0]["command"]
                .as_str()
                .expect("command string");
            assert!(
                command.contains("hook ") && command.contains("--harness codebuddy"),
                "{event}: command must route to the codebuddy adapter: {command}"
            );
        }
        // Reinstall is byte-identical (idempotent), and no foreign keys appear.
        install_hooks(home.path(), q).expect("second install");
        let after: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        assert_eq!(doc, after, "second install is byte-identical");
        assert!(after.get("allowUntrustedFrontmatterHooks").is_none());
    }

    #[test]
    fn commandcode_settings_json_omits_matcher_and_sweeps_cleanly() {
        let home = tempfile::tempdir().expect("home");
        let q = quirk("commandcode").expect("commandcode");
        let path = home.path().join(".commandcode/settings.json");
        // A pre-existing settings file with a foreign hook and a foreign key.
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(
            &path,
            serde_json::to_string_pretty(&serde_json::json!({
                "theme": "dark",
                "hooks": {
                    "SessionStart": [
                        {"hooks": [{"type": "command", "command": "./audit.sh"}]}
                    ],
                    "Notification": [
                        {"hooks": [{"type": "command", "command": "./notify.sh"}]}
                    ]
                }
            }))
            .expect("json"),
        )
        .expect("write");

        install_hooks(home.path(), q).expect("install");
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        let hooks = doc["hooks"].as_object().expect("hooks object");
        // Exactly the four events Command Code implements — never a dead one.
        for event in ["SessionStart", "PreToolUse", "PostToolUse", "Stop"] {
            let entries = hooks[event]
                .as_array()
                .unwrap_or_else(|| panic!("Command Code event {event} missing"));
            let ours = entries
                .iter()
                .find(|entry| is_stateroot_entry(entry))
                .unwrap_or_else(|| panic!("{event}: stateroot handler missing"));
            let handler = &ours["hooks"][0];
            let command = handler["command"].as_str().expect("command string");
            assert!(
                command.contains("hook ") && command.contains("--harness commandcode"),
                "{event}: command must route to the commandcode adapter: {command}"
            );
            // The matcher key must be absent: Command Code never matches on
            // SessionStart/Stop, and an omitted matcher matches every tool.
            assert!(
                !ours.as_object().expect("object").contains_key("matcher"),
                "{event}: matcher must be omitted"
            );
            let expected = if event == "SessionStart" { 30 } else { 15 };
            assert_eq!(handler["timeout"], expected, "{event}: timeout");
        }
        assert!(
            !hooks.contains_key("UserPromptSubmit") && !hooks.contains_key("PreCompact"),
            "events Command Code does not implement must never be registered"
        );
        // Foreign content survives: the foreign audit hook, the foreign event,
        // and the unrelated top-level key.
        assert_eq!(doc["theme"], "dark");
        assert!(hooks.contains_key("Notification"));
        let session_start = hooks["SessionStart"].as_array().expect("array");
        assert!(
            session_start
                .iter()
                .any(|entry| { entry["hooks"][0]["command"].as_str() == Some("./audit.sh") }),
            "foreign handler under our event must survive"
        );

        // Reinstall is byte-identical, and removal strips only our handlers.
        let peer_mod = home.path().join(".commandcode/mods/stateroot-peer.ts");
        let mod_source = std::fs::read_to_string(&peer_mod).expect("installed peer receiver");
        assert!(!mod_source.contains("__STATEROOT_"));
        install_hooks(home.path(), q).expect("second install");
        let after: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        assert_eq!(doc, after, "second install is byte-identical");

        remove_hooks(home.path(), q).expect("remove");
        assert!(!peer_mod.exists());
        std::fs::write(&peer_mod, "export default function operator() {}").expect("foreign mod");
        assert!(install_hooks(home.path(), q).is_err());
        remove_hooks(home.path(), q).expect("remove with foreign mod");
        assert_eq!(
            std::fs::read_to_string(&peer_mod).unwrap(),
            "export default function operator() {}"
        );
        let stripped: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        let stripped_hooks = stripped["hooks"].as_object().expect("hooks object");
        assert!(!stripped_hooks.contains_key("PreToolUse"));
        assert!(!stripped_hooks.contains_key("PostToolUse"));
        assert!(!stripped_hooks.contains_key("Stop"));
        assert_eq!(stripped["theme"], "dark");
        let survivors = stripped_hooks["SessionStart"].as_array().expect("array");
        assert_eq!(survivors.len(), 1, "only the foreign handler survives");
        assert_eq!(survivors[0]["hooks"][0]["command"], "./audit.sh");
    }
}
