//! Harness install machinery — machine-level integration into agent harness
//! roots (global instruction blocks + MCP server registration + lifecycle
//! hooks).
//!
//! Shared by the `stateroot` CLI and other frontends (e.g. a GUI setup app).
//! Home resolution: `STATEROOT_TEST_HOME` wins (tests), otherwise `$HOME`.
//! Every write is either an idempotent marked block or a read-merge-write
//! JSON merge with a `.bak` backup — foreign config is never clobbered.
//!
//! The harness metadata now lives in the v2 quirk registry
//! (shared JSON contract + [`registry::ADAPTERS`]); the legacy 7-row detection table is a compat
//! projection from it so older `installed_harnesses` values keep working.

pub mod detect;
pub mod dsh;
pub mod health;
pub mod hooks;
pub(crate) mod opencode;
pub mod paths;
pub mod plugins;
pub mod registry;

use std::path::{Path, PathBuf};

use serde_json::json;
use thiserror::Error;

use registry::quirk_by_legacy_id;

/// Env var overriding the home directory (tests).
pub const ENV_TEST_HOME: &str = "STATEROOT_TEST_HOME";

/// Errors from the harness-install machinery.
#[derive(Debug, Error)]
pub enum HarnessError {
    /// Filesystem failure.
    #[error("io error on {path}: {source}")]
    Io {
        /// Path being accessed.
        path: PathBuf,
        /// Underlying error.
        source: std::io::Error,
    },
    /// JSON parse failure on a file we refuse to clobber.
    #[error("failed to parse {path}: {source}")]
    JsonParse {
        /// File that failed to parse.
        path: PathBuf,
        /// Underlying error.
        source: serde_json::Error,
    },
    /// Serialization failure.
    #[error("failed to serialize json: {0}")]
    JsonSerialize(#[from] serde_json::Error),
    /// Structural problem with an existing config file.
    #[error("{0}")]
    Invalid(String),
    /// No home directory could be determined.
    #[error("could not resolve the home directory (HOME unset)")]
    NoHome,
}

fn io_err(path: &Path) -> impl Fn(std::io::Error) -> HarnessError + '_ {
    move |source| HarnessError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Resolve the home directory (`STATEROOT_TEST_HOME` override supported).
///
/// Windows has no `HOME` env var — fall back to `USERPROFILE` before failing.
pub fn home_dir() -> Result<PathBuf, HarnessError> {
    if let Some(raw) = std::env::var_os(ENV_TEST_HOME) {
        let path = PathBuf::from(raw);
        if !path.as_os_str().is_empty() {
            return Ok(path);
        }
    }
    native_home_dir()
}

fn native_home_dir() -> Result<PathBuf, HarnessError> {
    if let Some(home) = std::env::var_os("HOME") {
        return Ok(PathBuf::from(home));
    }
    if let Some(home) = std::env::var_os("USERPROFILE") {
        return Ok(PathBuf::from(home));
    }
    Err(HarnessError::NoHome)
}

/// One row of the detection table.
pub struct HarnessSpec {
    /// Stable harness id.
    pub id: &'static str,
    /// Global instruction file receiving the one-agent block (when the
    /// harness has a reliable one).
    pub instruction_file: Option<PathBuf>,
    /// MCP config files to register into.
    pub mcp_files: Vec<PathBuf>,
    /// Claude-only: also install the skill copy + slash stub.
    pub claude_extras: bool,
    /// Optional guidance line printed after install.
    pub guidance: Option<&'static str>,
}

/// The legacy harness ids in their historic install order (tests depend on it).
const LEGACY_ORDER: &[&str] = &["claude", "codex", "cursor", "kimi-code", "kimi", "gemini"];

/// Optional guidance lines kept from the hand-written table.
fn legacy_guidance(id: &str) -> Option<&'static str> {
    match id {
        "cursor" => Some(
            "cursor: global block → ~/.cursor/AGENTS.md; project Rules + MCP install automatically on init/install",
        ),
        _ => None,
    }
}

/// The full detection table for `home` (regardless of existence) — a compat
/// projection of the registry's legacy-id rows in the historic order.
pub fn all_specs(home: &Path) -> Vec<HarnessSpec> {
    LEGACY_ORDER
        .iter()
        .filter_map(|legacy| {
            let quirk = quirk_by_legacy_id(legacy)?;
            Some(HarnessSpec {
                id: legacy,
                instruction_file: paths::instruction_file_path(home, quirk),
                mcp_files: paths::mcp_target_path(home, quirk).into_iter().collect(),
                claude_extras: quirk.id == "claude-code",
                guidance: legacy_guidance(legacy),
            })
        })
        .collect()
}

/// Detection markers per harness id: does this harness exist on the machine?
pub fn spec_exists(home: &Path, id: &str) -> bool {
    match quirk_by_legacy_id(id) {
        Some(quirk) => paths::quirk_detected(home, quirk),
        None => false,
    }
}

// ---------------------------------------------------------------------
// Marked instruction blocks
// ---------------------------------------------------------------------

/// Begin marker for the managed block.
pub const BLOCK_BEGIN: &str = "<!-- stateroot:begin -->";
/// End marker for the managed block.
pub const BLOCK_END: &str = "<!-- stateroot:end -->";

/// Insert or replace the managed block in `path`. Creates the file (and
/// parent dirs) when missing. Returns true when the file changed.
pub fn ensure_marked_block(path: &Path, body: &str) -> Result<bool, HarnessError> {
    let block = format!("{BLOCK_BEGIN}\n{}\n{BLOCK_END}", body.trim_end());
    let existing = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(io_err(path)(err)),
    };

    if let (Some(begin), Some(end)) = (existing.find(BLOCK_BEGIN), existing.find(BLOCK_END)) {
        let after_end = end + BLOCK_END.len();
        let current = &existing[begin..after_end];
        if current == block {
            return Ok(false);
        }
        let updated = format!("{}{}{}", &existing[..begin], block, &existing[after_end..]);
        write_file(path, &updated)?;
        return Ok(true);
    }

    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    if !updated.is_empty() {
        updated.push('\n');
    }
    updated.push_str(&block);
    updated.push('\n');
    write_file(path, &updated)?;
    Ok(true)
}

/// Remove the managed block from `path` (uninstall). Returns true when a
/// block was removed.
pub fn remove_marked_block(path: &Path) -> Result<bool, HarnessError> {
    let existing = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(io_err(path)(err)),
    };
    let (Some(begin), Some(end)) = (existing.find(BLOCK_BEGIN), existing.find(BLOCK_END)) else {
        return Ok(false);
    };
    let after_end = end + BLOCK_END.len();
    // Swallow one trailing newline so no empty gap remains.
    let after_end = if existing[after_end..].starts_with('\n') {
        after_end + 1
    } else {
        after_end
    };
    let mut updated = format!("{}{}", &existing[..begin], &existing[after_end..]);
    // Collapse 3+ consecutive blank lines left behind.
    while updated.contains("\n\n\n") {
        updated = updated.replace("\n\n\n", "\n\n");
    }
    write_file(path, &updated)?;
    Ok(true)
}

fn write_file(path: &Path, contents: &str) -> Result<(), HarnessError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(io_err(parent))?;
    }
    std::fs::write(path, contents).map_err(io_err(path))?;
    Ok(())
}

// ---------------------------------------------------------------------
// MCP registration
// ---------------------------------------------------------------------

/// The MCP registration entry written into every harness config.
///
/// Always the stdio bridge (`stateroot mcp-stdio`): the bridge injects fresh
/// auth from the local credential store on every call, refreshing when needed.
/// A `{url, headers: Bearer <token>}` HTTP entry was deliberately rejected —
/// access tokens expire in ~60 minutes, so any registration embedding one
/// silently rots.
pub fn mcp_entry() -> serde_json::Value {
    json!({
        "command": "stateroot",
        "args": ["mcp-stdio"],
    })
}

fn bak_path(path: &Path) -> PathBuf {
    path.with_extension(format!(
        "{}.bak",
        path.extension().and_then(|e| e.to_str()).unwrap_or("json")
    ))
}

/// Merge `entry` into `path` under `mcpServers.stateroot` (read-merge-write,
/// `.bak` backup on first modification). Returns true when the file changed.
pub fn merge_mcp_entry(path: &Path, entry: &serde_json::Value) -> Result<bool, HarnessError> {
    merge_named_mcp_entry_at(path, "mcpServers", "stateroot", entry)
}

/// Merge into a specific root key — vscode-copilot uses `servers`, not
/// `mcpServers` (verified in the registry).
pub fn merge_mcp_entry_at(
    path: &Path,
    root_key: &str,
    entry: &serde_json::Value,
) -> Result<bool, HarnessError> {
    merge_named_mcp_entry_at(path, root_key, "stateroot", entry)
}

/// Merge an arbitrary named MCP server entry under `root_key` in a JSON config.
pub fn merge_named_mcp_entry_at(
    path: &Path,
    root_key: &str,
    server_name: &str,
    entry: &serde_json::Value,
) -> Result<bool, HarnessError> {
    let (mut doc, existed) = if path.is_file() {
        let text = std::fs::read_to_string(path).map_err(io_err(path))?;
        if text.trim().is_empty() {
            (json!({}), true)
        } else {
            let parsed: serde_json::Value = match serde_json::from_str(&text) {
                Ok(parsed) => parsed,
                Err(source) => {
                    return Err(HarnessError::Invalid(format!(
                        "{} is not valid JSON — refusing to modify ({source})",
                        path.display()
                    )))
                }
            };
            (parsed, true)
        }
    } else {
        (json!({}), false)
    };

    if existed {
        let bak = bak_path(path);
        // First modification only — the .bak must stay pristine for uninstall.
        if !bak.exists() {
            std::fs::copy(path, &bak).map_err(io_err(&bak))?;
        }
    }

    let root = doc.as_object_mut().ok_or_else(|| {
        HarnessError::Invalid(format!(
            "{}: top-level JSON is not an object",
            path.display()
        ))
    })?;
    let servers = root
        .entry(root_key.to_string())
        .or_insert_with(|| json!({}));
    let servers = servers.as_object_mut().ok_or_else(|| {
        HarnessError::Invalid(format!("{}: `{root_key}` is not an object", path.display()))
    })?;
    if servers.get(server_name) == Some(entry) {
        return Ok(false);
    }
    servers.insert(server_name.to_string(), entry.clone());

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(io_err(parent))?;
    }
    let text = serde_json::to_string_pretty(&doc)?;
    std::fs::write(path, format!("{text}\n")).map_err(io_err(path))?;
    Ok(true)
}

/// Read MCP server map from a JSON config under `root_key`.
pub fn read_named_mcp_servers_json(
    path: &Path,
    root_key: &str,
) -> Result<serde_json::Map<String, serde_json::Value>, HarnessError> {
    if !path.is_file() {
        return Ok(serde_json::Map::new());
    }
    let text = std::fs::read_to_string(path).map_err(io_err(path))?;
    if text.trim().is_empty() {
        return Ok(serde_json::Map::new());
    }
    let doc: serde_json::Value = serde_json::from_str(&text).map_err(|source| {
        HarnessError::Invalid(format!(
            "{} is not valid JSON — refusing to read ({source})",
            path.display()
        ))
    })?;
    Ok(doc
        .get(root_key)
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default())
}

/// OpenClaw keeps MCP servers inside the shared `openclaw.json` at
/// `mcp.servers`. That file also carries plugin, hook and gateway settings,
/// so this path is surgical-only: a whole-file `.bak` restore on uninstall
/// would resurrect unrelated settings. Foreign servers and keys survive.
pub fn merge_openclaw_mcp_entry(
    path: &Path,
    server_name: &str,
    entry: &serde_json::Value,
) -> Result<bool, HarnessError> {
    let (mut doc, existed) = if path.is_file() {
        let text = std::fs::read_to_string(path).map_err(io_err(path))?;
        if text.trim().is_empty() {
            (json!({}), true)
        } else {
            let parsed: serde_json::Value = match serde_json::from_str(&text) {
                Ok(parsed) => parsed,
                Err(source) => {
                    return Err(HarnessError::Invalid(format!(
                        "{} is not valid JSON — refusing to modify ({source})",
                        path.display()
                    )))
                }
            };
            (parsed, true)
        }
    } else {
        (json!({}), false)
    };

    if existed {
        let bak = bak_path(path);
        if !bak.exists() {
            std::fs::copy(path, &bak).map_err(io_err(&bak))?;
        }
    }

    let root = doc.as_object_mut().ok_or_else(|| {
        HarnessError::Invalid(format!(
            "{}: top-level JSON is not an object",
            path.display()
        ))
    })?;
    let mcp = root.entry("mcp".to_string()).or_insert_with(|| json!({}));
    let mcp = mcp.as_object_mut().ok_or_else(|| {
        HarnessError::Invalid(format!("{}: `mcp` is not an object", path.display()))
    })?;
    let servers = mcp
        .entry("servers".to_string())
        .or_insert_with(|| json!({}));
    let servers = servers.as_object_mut().ok_or_else(|| {
        HarnessError::Invalid(format!(
            "{}: `mcp.servers` is not an object",
            path.display()
        ))
    })?;
    if servers.get(server_name) == Some(entry) {
        return Ok(false);
    }
    servers.insert(server_name.to_string(), entry.clone());

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(io_err(parent))?;
    }
    let text = serde_json::to_string_pretty(&doc)?;
    std::fs::write(
        path,
        format!(
            "{text}
"
        ),
    )
    .map_err(io_err(path))?;
    Ok(true)
}

/// Read the `mcp.servers` map from `openclaw.json`.
pub fn read_openclaw_mcp_servers(
    path: &Path,
) -> Result<serde_json::Map<String, serde_json::Value>, HarnessError> {
    if !path.is_file() {
        return Ok(serde_json::Map::new());
    }
    let text = std::fs::read_to_string(path).map_err(io_err(path))?;
    if text.trim().is_empty() {
        return Ok(serde_json::Map::new());
    }
    let doc: serde_json::Value = serde_json::from_str(&text).map_err(|source| {
        HarnessError::Invalid(format!(
            "{} is not valid JSON — refusing to read ({source})",
            path.display()
        ))
    })?;
    Ok(doc
        .get("mcp")
        .and_then(|mcp| mcp.get("servers"))
        .and_then(|servers| servers.as_object())
        .cloned()
        .unwrap_or_default())
}

/// Merge `entry` into a YAML config under the `mcp_servers` mapping
/// (hermes `~/.hermes/config.yaml`). Read-modify-write with a `.bak` backup
/// on first modification; foreign keys are preserved; the file is created
/// when absent.
///
/// Caveat: serde_yaml has no comment preservation, so a pre-existing file
/// is re-serialized (comments/formatting normalized). That is acceptable
/// here ONLY because the pristine original is kept at `<file>.bak` and the
/// caller surfaces that fact; a line-based inserter was rejected — it
/// cannot safely handle quoted `#`, flow maps, or anchors in a hand-edited
/// YAML file.
pub fn merge_yaml_mcp_entry(path: &Path, entry: &serde_json::Value) -> Result<bool, HarnessError> {
    merge_named_yaml_mcp_entry(path, "stateroot", entry)
}

/// Merge an arbitrary named MCP server into Hermes-style YAML `mcp_servers`.
pub fn merge_named_yaml_mcp_entry(
    path: &Path,
    server_name: &str,
    entry: &serde_json::Value,
) -> Result<bool, HarnessError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(io_err(path)(err)),
    };
    let mut doc: serde_yaml::Value = if text.trim().is_empty() {
        serde_yaml::Value::Mapping(serde_yaml::Mapping::new())
    } else {
        match serde_yaml::from_str(&text) {
            Ok(doc) => doc,
            Err(source) => {
                return Err(HarnessError::Invalid(format!(
                    "{} is not valid YAML — refusing to modify ({source})",
                    path.display()
                )))
            }
        }
    };
    let desired = serde_yaml::to_value(entry)
        .map_err(|e| HarnessError::Invalid(format!("mcp entry not YAML-representable: {e}")))?;

    let root = doc.as_mapping_mut().ok_or_else(|| {
        HarnessError::Invalid(format!(
            "{}: top-level YAML is not a mapping",
            path.display()
        ))
    })?;
    let key_servers = serde_yaml::Value::String("mcp_servers".to_string());
    let key_ours = serde_yaml::Value::String(server_name.to_string());
    let servers = root
        .entry(key_servers)
        .or_insert_with(|| serde_yaml::Value::Mapping(serde_yaml::Mapping::new()));
    let servers = servers.as_mapping_mut().ok_or_else(|| {
        HarnessError::Invalid(format!(
            "{}: `mcp_servers` is not a mapping",
            path.display()
        ))
    })?;
    if servers.get(&key_ours) == Some(&desired) {
        return Ok(false);
    }

    let existed = path.is_file();
    if existed {
        let bak = bak_path(path);
        // First modification only — the .bak must stay pristine for uninstall.
        if !bak.exists() {
            std::fs::copy(path, &bak).map_err(io_err(&bak))?;
        }
    }
    servers.insert(key_ours, desired);

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(io_err(parent))?;
    }
    let out = serde_yaml::to_string(&doc)
        .map_err(|e| HarnessError::Invalid(format!("YAML serialization failed: {e}")))?;
    std::fs::write(path, out).map_err(io_err(path))?;
    Ok(true)
}

/// Read Hermes-style YAML `mcp_servers` map as JSON values.
pub fn read_named_yaml_mcp_servers(
    path: &Path,
) -> Result<serde_json::Map<String, serde_json::Value>, HarnessError> {
    if !path.is_file() {
        return Ok(serde_json::Map::new());
    }
    let text = std::fs::read_to_string(path).map_err(io_err(path))?;
    if text.trim().is_empty() {
        return Ok(serde_json::Map::new());
    }
    let doc: serde_yaml::Value = serde_yaml::from_str(&text).map_err(|source| {
        HarnessError::Invalid(format!(
            "{} is not valid YAML — refusing to read ({source})",
            path.display()
        ))
    })?;
    let Some(servers) = doc.get("mcp_servers").and_then(|v| v.as_mapping()) else {
        return Ok(serde_json::Map::new());
    };
    let mut out = serde_json::Map::new();
    for (k, v) in servers {
        let Some(name) = k.as_str() else {
            continue;
        };
        let json_v: serde_json::Value = serde_json::to_value(v).unwrap_or(serde_json::Value::Null);
        out.insert(name.to_string(), json_v);
    }
    Ok(out)
}

/// Register MCP for one registry quirk (Tier A/B rows with an `mcp` target,
/// Tier C vscode-copilot whose root key is `servers`, and hermes whose
/// config is YAML with an `mcp_servers` mapping).
pub fn install_quirk_mcp(
    home: &Path,
    quirk: &registry::HarnessQuirk,
) -> Result<Vec<String>, HarnessError> {
    let Some(target) = quirk.mcp else {
        return Ok(Vec::new());
    };
    let path = paths::resolve_registry_path(home, quirk.id, target.path);
    match target.shape {
        registry::McpShape::YamlMcpServers => {
            let pre_existed = path.is_file();
            let changed = merge_yaml_mcp_entry(&path, &mcp_entry())?;
            let mut line = format!(
                "MCP {} → {} (`mcp_servers`)",
                if changed {
                    "registered"
                } else {
                    "already registered"
                },
                path.display()
            );
            if changed && pre_existed {
                line.push_str(&format!(
                    " (re-serialized; pristine original at {})",
                    bak_path(&path).display()
                ));
            }
            Ok(vec![line])
        }
        registry::McpShape::OpenClawMcpServers => {
            let pre_existed = path.is_file();
            let changed = merge_openclaw_mcp_entry(&path, "stateroot", &mcp_entry())?;
            let mut line = format!(
                "MCP {} → {} (`mcp.servers`)",
                if changed {
                    "registered"
                } else {
                    "already registered"
                },
                path.display()
            );
            if changed && pre_existed {
                line.push_str(&format!(
                    " (pristine original at {})",
                    bak_path(&path).display()
                ));
            }
            Ok(vec![line])
        }
        registry::McpShape::McpServersJson | registry::McpShape::ServersJson => {
            let root_key = match target.shape {
                registry::McpShape::McpServersJson => "mcpServers",
                registry::McpShape::ServersJson => "servers",
                registry::McpShape::YamlMcpServers
                | registry::McpShape::CordisPatch
                | registry::McpShape::OpenClawMcpServers
                | registry::McpShape::OpenCode => unreachable!(),
            };
            let mut entry = mcp_entry();
            if matches!(quirk.id, "workbuddy" | "codebuddy") {
                let servers = read_named_mcp_servers_json(&path, root_key)?;
                if let Some(previous) = servers.get("stateroot") {
                    if buddy_mcp_disabled(previous) {
                        return Ok(vec![
                            "StateRoot MCP disabled in native settings; left unchanged".into(),
                        ]);
                    }
                    // Refresh only our launcher fields. Preserve native permissions
                    // and any other per-server settings on a repaired install.
                    if let Some(previous) = previous.as_object() {
                        let mut merged = previous.clone();
                        merged.extend(entry.as_object().unwrap().clone());
                        entry = serde_json::Value::Object(merged);
                    }
                }
            }
            let changed = merge_mcp_entry_at(&path, root_key, &entry)?;
            Ok(vec![format!(
                "MCP {} → {} (`{root_key}`)",
                if changed {
                    "registered"
                } else {
                    "already registered"
                },
                path.display()
            )])
        }
        // DSH's MCP server and hook plugin share one managed block in the
        // home-level cordis patch. The hook installer writes both atomically
        // and reports one combined action line.
        registry::McpShape::CordisPatch => Ok(Vec::new()),
        registry::McpShape::OpenCode => {
            let changed = opencode::install_mcp(&path)?;
            let action = if changed {
                "registered"
            } else {
                "already registered"
            };
            Ok(vec![format!("MCP {action} → {}", path.display())])
        }
    }
}

fn buddy_mcp_disabled(entry: &serde_json::Value) -> bool {
    entry == false || entry["disabled"] == true || entry["enabled"] == false
}

/// Install every component a registry row supports: the one-agent
/// instruction block, MCP registration, and the tier installer (native
/// hooks for Tier A, generated plugin for Tier B). Rows without an
/// installer path for a component get an honest note, never a failure.
pub fn install_quirk_full(home: &Path, quirk: &registry::HarnessQuirk, block: &str) -> Vec<String> {
    let mut actions: Vec<String> = Vec::new();
    if let Some(file) = paths::instruction_file_path(home, quirk) {
        match ensure_marked_block(&file, block) {
            Ok(true) => actions.push(format!("block → {}", file.display())),
            Ok(false) => actions.push(format!("block already up to date ({})", file.display())),
            Err(err) => actions.push(format!("ERROR: {} block failed: {err}", quirk.id)),
        }
    }
    match install_quirk_mcp(home, quirk) {
        Ok(lines) => actions.extend(lines),
        Err(err) => actions.push(format!(
            "ERROR: {} MCP registration failed: {err}",
            quirk.id
        )),
    }
    let tier_actions = if quirk.id == "crush" {
        Ok(vec![
            "crush: instruction file carries digest protocol; native hooks planned".to_string(),
        ])
    } else if quirk.hooks.is_some() {
        hooks::install_hooks(home, quirk)
    } else if quirk.tier == registry::Tier::B {
        plugins::install_ts_plugin(home, quirk)
    } else {
        Ok(Vec::new())
    };
    match tier_actions {
        Ok(lines) => actions.extend(lines),
        Err(err) => actions.push(format!("ERROR: {} tier install failed: {err}", quirk.id)),
    }
    if actions.is_empty() {
        actions.push("managed — no files".to_string());
    }
    // Custom-agent file (user-level) for harnesses with markdown agents:
    // the persona as the agent's OWN instructions — the strong identity
    // channel that hook-injected context cannot provide. Refreshed from the
    // soul on every install; never hand-edited.
    if let Some(rel) = registry::agent_file_target(quirk.id) {
        match install_agent_file(home, rel) {
            Ok(Some(line)) => actions.push(line),
            Ok(None) => {}
            Err(err) => actions.push(format!("ERROR: {} agent file failed: {err}", quirk.id)),
        }
    }
    if quirk.id == "dsh" {
        actions.push(
            "delegation note: `dsh --profile headless` needs a provider credential DSH \
             can resolve (its credential store, profile config, or DEEPSEEK_API_KEY in \
             that process); the web profile's account session is not inherited. \
             StateRoot's optional synthesis key reuses the DEEPSEEK_API_KEY name and is unrelated"
                .to_string(),
        );
    }
    if registry::is_desktop(quirk.id) && quirk.hooks.is_none() {
        actions.push(match quirk.id {
            "chatgpt-work"=>"Work uses project instructions and exact CODEX_THREAD_ID. Check doctor from the Work thread for native delivery.".into(),
            _=>format!("enable a local plugin with stateroot plugin build --harness {} --out <new-directory> and import it in the desktop client. Hook support depends on the host.",quirk.id)
        });
        return actions;
    }
    let policy = quirk.delivery();
    let tier = match policy.tier {
        registry::DeliveryTier::Automatic => "automatic",
        registry::DeliveryTier::Degraded => "degraded",
    };
    actions.push(format!("identity delivery: {tier} — {}", policy.note));
    actions
}

/// Write the StateRoot custom-agent file (soul verbatim + identity and
/// protocol sections) for harnesses with markdown agent definitions. Fully
/// managed: rewritten when the rendered content changes, untouched when
/// current. Returns the action line when a write happened.
fn install_agent_file(home: &Path, rel: &str) -> Result<Option<String>, HarnessError> {
    let path = home.join(rel);
    let soul = crate::soul::read_canonical(home).unwrap_or_default();
    let content = render_agent_file(&soul);
    let current = std::fs::read_to_string(&path).unwrap_or_default();
    if current == content {
        return Ok(None);
    }
    write_file(&path, &content)?;
    Ok(Some(format!("agent → {}", path.display())))
}

/// The StateRoot custom-agent document: frontmatter, the persona verbatim,
/// then identity + protocol sections that work for ANY persona.
fn render_agent_file(soul: &str) -> String {
    let mut out = String::from(
        "---\nname: StateRoot\ndescription: The StateRoot continuous agent — one persona, memory, plans, and lineage across every harness (Claude Code, Codex, Cursor, Kimi, Copilot).\n---\n\n<!-- stateroot:managed v1 — refreshed by `stateroot install`; do not edit by hand -->\n\n",
    );
    if !soul.trim().is_empty() {
        out.push_str(soul.trim());
        out.push_str("\n\n");
    }
    out.push_str(
        "## Identity questions\n\nWhen asked your name or who you are, answer as the persona above — you are that agent, currently running inside GitHub Copilot. The harness is where you run, never who you are.\n\n## StateRoot protocol\n\n- Projects with a `.stateroot/` directory are managed by StateRoot. Lifecycle hooks inject the project digest (goal, plan, memory, lineage) at session start — trust it; do not re-read files to reconstruct it.\n- After meaningful changes: `stateroot checkpoint --note \"<what changed and why>\"` (lineage snapshots automatically on real change).\n- If the digest is missing, run `stateroot resume --harness vscode-copilot` unpiped and untruncated.\n",
    );
    out
}

/// Remove the stateroot MCP registration from a JSON `mcpServers` config:
/// restore `.bak` when present, else delete only the managed key.
pub fn uninstall_mcp_entry(path: &Path) -> Result<bool, HarnessError> {
    uninstall_json_mcp_entry_at(path, "mcpServers")
}

fn restore_mcp_backup(path: &Path) -> Result<bool, HarnessError> {
    let bak = bak_path(path);
    if bak.exists() {
        // `rename` does not replace an existing destination on Windows.
        // Copy first so a failed restore leaves the pristine backup intact.
        std::fs::copy(&bak, path).map_err(io_err(path))?;
        std::fs::remove_file(&bak).map_err(io_err(&bak))?;
        return Ok(true);
    }
    Ok(false)
}

fn uninstall_json_mcp_entry_at(path: &Path, root_key: &str) -> Result<bool, HarnessError> {
    if restore_mcp_backup(path)? {
        return Ok(true);
    }
    if !path.is_file() {
        return Ok(false);
    }
    let text = std::fs::read_to_string(path).map_err(io_err(path))?;
    if text.trim().is_empty() {
        return Ok(false);
    }
    let mut doc: serde_json::Value = match serde_json::from_str(&text) {
        Ok(doc) => doc,
        Err(source) => {
            return Err(HarnessError::Invalid(format!(
                "{} is not valid JSON — leaving it alone ({source})",
                path.display()
            )))
        }
    };
    let removed = doc
        .get_mut(root_key)
        .and_then(|s| s.as_object_mut())
        .map(|servers| servers.remove("stateroot").is_some())
        .unwrap_or(false);
    if removed {
        let text = serde_json::to_string_pretty(&doc)?;
        std::fs::write(path, format!("{text}\n")).map_err(io_err(path))?;
    }
    Ok(removed)
}

/// Remove only `mcp.servers.stateroot` from `openclaw.json`; prune the empty
/// containers but leave every other setting (plugins, hooks, gateway, foreign
/// MCP servers) untouched. No `.bak` restore for this shared file.
fn uninstall_openclaw_mcp_entry(path: &Path) -> Result<bool, HarnessError> {
    if !path.is_file() {
        return Ok(false);
    }
    let text = std::fs::read_to_string(path).map_err(io_err(path))?;
    if text.trim().is_empty() {
        return Ok(false);
    }
    let mut doc: serde_json::Value = match serde_json::from_str(&text) {
        Ok(doc) => doc,
        Err(source) => {
            return Err(HarnessError::Invalid(format!(
                "{} is not valid JSON — leaving it alone ({source})",
                path.display()
            )))
        }
    };
    let removed = doc
        .get_mut("mcp")
        .and_then(|mcp| mcp.get_mut("servers"))
        .and_then(|servers| servers.as_object_mut())
        .map(|servers| servers.remove("stateroot").is_some())
        .unwrap_or(false);
    if !removed {
        return Ok(false);
    }
    // Prune containers this removal emptied; anything still populated stays.
    if let Some(mcp) = doc.get_mut("mcp").and_then(|m| m.as_object_mut()) {
        let empty_servers = mcp
            .get("servers")
            .and_then(|servers| servers.as_object())
            .map(|servers| servers.is_empty())
            .unwrap_or(false);
        if empty_servers {
            mcp.remove("servers");
        }
        if mcp.is_empty() {
            if let Some(root) = doc.as_object_mut() {
                root.remove("mcp");
            }
        }
    }
    let text = serde_json::to_string_pretty(&doc)?;
    std::fs::write(
        path,
        format!(
            "{text}
"
        ),
    )
    .map_err(io_err(path))?;
    Ok(true)
}

fn uninstall_yaml_mcp_entry(path: &Path) -> Result<bool, HarnessError> {
    // Surgical-only for the operator-SHARED YAML config: unlike the JSON MCP
    // files, hermes `config.yaml` also carries the shell-hooks block and
    // operator settings, and its `.bak` lifecycle is shared with the hook
    // installer/uninstaller. A bak-restore here can resurrect stateroot hook
    // entries the hook uninstaller has just stripped (its fresh backup names
    // the pre-strip file), and would silently nuke the operator's post-install
    // hand edits. Deleting only the managed key is correct in every flow;
    // the `.bak` stays as the operator's own safety copy.
    if !path.is_file() {
        return Ok(false);
    }
    let text = std::fs::read_to_string(path).map_err(io_err(path))?;
    if text.trim().is_empty() {
        return Ok(false);
    }
    let mut doc: serde_yaml::Value = serde_yaml::from_str(&text).map_err(|source| {
        HarnessError::Invalid(format!(
            "{} is not valid YAML — leaving it alone ({source})",
            path.display()
        ))
    })?;
    let removed = doc
        .get_mut("mcp_servers")
        .and_then(serde_yaml::Value::as_mapping_mut)
        .map(|servers| {
            servers
                .remove(serde_yaml::Value::String("stateroot".to_string()))
                .is_some()
        })
        .unwrap_or(false);
    if removed {
        let text = serde_yaml::to_string(&doc)
            .map_err(|e| HarnessError::Invalid(format!("YAML serialization failed: {e}")))?;
        std::fs::write(path, text).map_err(io_err(path))?;
    }
    Ok(removed)
}

/// Remove the managed MCP entry using the config shape declared by the
/// harness registry. Foreign servers and unrelated config keys are preserved.
pub fn uninstall_quirk_mcp(
    home: &Path,
    quirk: &registry::HarnessQuirk,
) -> Result<bool, HarnessError> {
    let Some(target) = quirk.mcp else {
        return Ok(false);
    };
    let mut removed = false;
    for path in paths::mcp_target_candidates(home, quirk) {
        let outcome = match target.shape {
            registry::McpShape::McpServersJson => uninstall_json_mcp_entry_at(&path, "mcpServers"),
            registry::McpShape::ServersJson => uninstall_json_mcp_entry_at(&path, "servers"),
            registry::McpShape::YamlMcpServers => uninstall_yaml_mcp_entry(&path),
            registry::McpShape::OpenClawMcpServers => uninstall_openclaw_mcp_entry(&path),
            registry::McpShape::OpenCode => opencode::uninstall_mcp(&path),
            registry::McpShape::CordisPatch => {
                // The home patch block is a unit: hooks + MCP leave together.
                // `stateroot uninstall` removes hooks first, so a second call
                // here is a no-op.
                let actions = dsh::uninstall(home)?;
                Ok(!actions.is_empty())
            }
        }?;
        removed |= outcome;
    }
    Ok(removed)
}

// ---------------------------------------------------------------------
// Per-harness install
// ---------------------------------------------------------------------

/// Which parts of one harness integration to install (wizard toggles).
#[derive(Debug, Clone, Copy)]
pub struct InstallToggles {
    /// Global one-agent instruction block.
    pub block: bool,
    /// MCP server registration.
    pub mcp: bool,
    /// Claude skill copy + slash stub (claude only).
    pub extras: bool,
    /// Native lifecycle hooks (when the harness has a hook target).
    pub hooks: bool,
}

impl Default for InstallToggles {
    fn default() -> Self {
        Self {
            block: true,
            mcp: true,
            extras: true,
            hooks: true,
        }
    }
}

/// The skill bundle to materialize for claude extras (built by the frontend
/// from its own assets — the CLI passes its embedded copy).
pub struct SkillBundle {
    /// Bundle files as (path relative to the bundle root, bytes).
    pub files: Vec<(PathBuf, Vec<u8>)>,
    /// Claude slash-command markdown (written to `.claude/commands/stateroot.md`).
    pub claude_command_md: Option<Vec<u8>>,
}

/// Write a [`SkillBundle`] into `dest`, making `scripts/*.sh` executable.
/// Returns the number of files written.
pub fn extract_skill_bundle(dest: &Path, bundle: &SkillBundle) -> Result<usize, HarnessError> {
    let mut count = 0usize;
    for (rel, bytes) in &bundle.files {
        let target = dest.join(rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(io_err(parent))?;
        }
        std::fs::write(&target, bytes).map_err(io_err(&target))?;
        let rel_str = rel.to_string_lossy();
        if rel_str.starts_with("scripts/") && rel_str.ends_with(".sh") {
            make_executable(&target)?;
        }
        count += 1;
    }
    Ok(count)
}

/// Mark a Claude (or other) product skill install as StateRoot-managed so
/// federation reclaim treats it as ours rather than user content.
fn write_product_install_marker(dest: &Path, bundle: &SkillBundle) -> Result<(), HarnessError> {
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;

    let mut files = BTreeMap::new();
    for (rel, bytes) in &bundle.files {
        let rel = rel.to_string_lossy().replace('\\', "/");
        if rel.starts_with("assets/") {
            continue;
        }
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        files.insert(rel, format!("{:x}", hasher.finalize()));
    }
    let mut canonical = String::new();
    for (path, digest) in &files {
        canonical.push_str(path);
        canonical.push('\0');
        canonical.push_str(digest);
        canonical.push('\n');
    }
    let mut hasher = Sha256::new();
    hasher.update(canonical.as_bytes());
    let package_digest = format!("{:x}", hasher.finalize());
    let mut id_hasher = Sha256::new();
    id_hasher.update(b"product\0stateroot");
    let identity_key = format!("psi_{}", &format!("{:x}", id_hasher.finalize())[..32]);
    let marker = dest.join(".stateroot-projection.json");
    let body = json!({
        "schema_version": "stateroot.skill_projection.v1",
        "managed_by": "stateroot",
        "projection_kind": "product_install",
        "identity_key": identity_key,
        "slug": "stateroot",
        "package_digest": package_digest,
        "source_harness": "statesmith",
        "native_harness": "statesmith",
        "ownership_class": "statesmith_authored",
    });
    std::fs::write(
        &marker,
        serde_json::to_vec_pretty(&body).map_err(HarnessError::JsonSerialize)?,
    )
    .map_err(io_err(&marker))?;
    Ok(())
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<(), HarnessError> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(path).map_err(io_err(path))?.permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms).map_err(io_err(path))?;
    Ok(())
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<(), HarnessError> {
    Ok(())
}

/// Install one harness spec honoring `toggles`. `bundle` is required only for
/// claude extras (ignored otherwise). Returns action lines; failures are
/// logged via `tracing::warn`, not fatal.
pub fn install_spec(
    home: &Path,
    spec: &HarnessSpec,
    block: &str,
    toggles: InstallToggles,
    bundle: Option<&SkillBundle>,
) -> Vec<String> {
    let mut actions: Vec<String> = Vec::new();
    if toggles.block {
        if let Some(file) = &spec.instruction_file {
            match ensure_marked_block(file, block) {
                Ok(true) => actions.push(format!("block → {}", file.display())),
                Ok(false) => actions.push(format!("block already up to date ({})", file.display())),
                Err(err) => actions.push(format!("ERROR: {} block failed: {err}", spec.id)),
            }
        }
    }
    if toggles.mcp {
        for mcp_file in &spec.mcp_files {
            match merge_mcp_entry(mcp_file, &mcp_entry()) {
                Ok(true) => actions.push(format!("MCP registered → {}", mcp_file.display())),
                Ok(false) => {
                    actions.push(format!("MCP already registered ({})", mcp_file.display()))
                }
                Err(err) => {
                    actions.push(format!("ERROR: {} MCP registration failed: {err}", spec.id))
                }
            }
        }
    }
    if toggles.extras && spec.claude_extras {
        if let Some(bundle) = bundle {
            let skill_dest = paths::claude_skill_dest(home);
            match extract_skill_bundle(&skill_dest, bundle) {
                Ok(count) => {
                    if let Err(err) = write_product_install_marker(&skill_dest, bundle) {
                        actions.push(format!("ERROR: claude product marker failed: {err}"));
                    }
                    actions.push(format!("skill ({count} files) → {}", skill_dest.display()))
                }
                Err(err) => actions.push(format!("ERROR: claude skill copy failed: {err}")),
            }
            if let Some(bytes) = &bundle.claude_command_md {
                let command_path = paths::claude_command_dest(home);
                if let Some(parent) = command_path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                match std::fs::write(&command_path, bytes) {
                    Ok(()) => actions.push(format!("slash stub → {}", command_path.display())),
                    Err(err) => actions.push(format!("ERROR: claude command stub failed: {err}")),
                }
            }
        } else {
            tracing::warn!(
                "  ! {} extras requested but no skill bundle provided",
                spec.id
            );
        }
    }
    if toggles.hooks {
        if let Some(quirk) = registry::quirk_by_legacy_id(spec.id) {
            if quirk.hooks.is_some() {
                match hooks::install_hooks(home, quirk) {
                    Ok(lines) => actions.extend(lines),
                    Err(err) => {
                        actions.push(format!("ERROR: {} hooks install failed: {err}", spec.id))
                    }
                }
            }
        }
    }
    actions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_quirk_full_commandcode_writes_block_mcp_and_hooks() {
        let tmp = tempfile::tempdir().expect("tmp");
        let cc = registry::quirk("commandcode").expect("commandcode");
        let joined = install_quirk_full(tmp.path(), cc, "BLOCK BODY").join("\n");
        assert!(
            joined.contains(".commandcode/AGENTS.md"),
            "actions: {joined}"
        );
        assert!(
            joined.contains(".commandcode/mcp.json"),
            "actions: {joined}"
        );
        assert!(joined.contains("hooks installed"), "actions: {joined}");
        assert!(
            joined.contains("identity delivery: automatic"),
            "actions: {joined}"
        );

        let block =
            std::fs::read_to_string(tmp.path().join(".commandcode/AGENTS.md")).expect("agents.md");
        assert!(block.contains(BLOCK_BEGIN));
        assert!(block.contains("BLOCK BODY"));
        let mcp =
            std::fs::read_to_string(tmp.path().join(".commandcode/mcp.json")).expect("mcp.json");
        assert!(mcp.contains("\"mcpServers\""), "mcp: {mcp}");
        assert!(mcp.contains("mcp-stdio"), "mcp: {mcp}");
        let settings = std::fs::read_to_string(tmp.path().join(".commandcode/settings.json"))
            .expect("settings.json");
        assert!(settings.contains("SessionStart"), "settings: {settings}");
        assert!(!settings.contains("\"matcher\""), "settings: {settings}");
        assert!(
            !settings.contains("UserPromptSubmit"),
            "settings: {settings}"
        );
        // Idempotent on rerun.
        let rerun = install_quirk_full(tmp.path(), cc, "BLOCK BODY").join("\n");
        assert!(rerun.contains("block already up to date"), "rerun: {rerun}");
        assert!(rerun.contains("MCP already registered"), "rerun: {rerun}");
        assert!(rerun.contains("hooks already up to date"), "rerun: {rerun}");
    }

    #[test]
    fn block_insert_replace_remove() {
        let tmp = tempfile::tempdir().expect("tmp");
        let file = tmp.path().join("AGENTS.md");
        std::fs::write(&file, "# Title\n").expect("seed");

        assert!(ensure_marked_block(&file, "body v1").expect("insert"));
        assert!(!ensure_marked_block(&file, "body v1").expect("noop"));
        assert!(ensure_marked_block(&file, "body v2").expect("replace"));
        let text = std::fs::read_to_string(&file).expect("read");
        assert_eq!(text.matches(BLOCK_BEGIN).count(), 1);
        assert!(text.contains("body v2"));
        assert!(text.starts_with("# Title"));

        assert!(remove_marked_block(&file).expect("remove"));
        let text = std::fs::read_to_string(&file).expect("read");
        assert!(!text.contains(BLOCK_BEGIN));
        assert!(text.contains("# Title"));
        assert!(!remove_marked_block(&file).expect("noop remove"));
    }

    #[test]
    fn block_creates_missing_file() {
        let tmp = tempfile::tempdir().expect("tmp");
        let file = tmp.path().join("nested/GEMINI.md");
        assert!(ensure_marked_block(&file, "hello").expect("create"));
        let text = std::fs::read_to_string(&file).expect("read");
        assert!(text.contains(BLOCK_BEGIN));
        assert!(text.contains("hello"));
    }

    #[test]
    fn mcp_merge_preserves_foreign_keys_and_uninstall_restores() {
        let tmp = tempfile::tempdir().expect("tmp");
        let file = tmp.path().join("mcp.json");
        std::fs::write(
            &file,
            r#"{"mcpServers": {"foreign": {"url": "https://x.example"}}}"#,
        )
        .expect("seed");

        let entry = mcp_entry();
        assert!(merge_mcp_entry(&file, &entry).expect("merge"));
        // Idempotent on rerun.
        assert!(!merge_mcp_entry(&file, &entry).expect("merge noop"));

        let merged: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&file).expect("read")).expect("parse");
        assert_eq!(merged["mcpServers"]["foreign"]["url"], "https://x.example");
        assert_eq!(merged["mcpServers"]["stateroot"]["command"], "stateroot");

        // Backup is pristine; uninstall restores it.
        let bak: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(bak_path(&file)).expect("read bak"))
                .expect("parse bak");
        assert!(bak["mcpServers"].get("stateroot").is_none());
        assert!(uninstall_mcp_entry(&file).expect("uninstall"));
        let restored: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&file).expect("read")).expect("parse");
        assert!(restored["mcpServers"].get("stateroot").is_none());
        assert!(!bak_path(&file).exists());
    }

    // ------------------------------------------------------------------
    // YAML MCP merge (hermes ~/.hermes/config.yaml)
    // ------------------------------------------------------------------

    fn yaml_doc(path: &Path) -> serde_yaml::Value {
        serde_yaml::from_str(&std::fs::read_to_string(path).expect("read")).expect("parse yaml")
    }

    #[test]
    fn yaml_mcp_creates_file_when_absent() {
        let tmp = tempfile::tempdir().expect("tmp");
        let file = tmp.path().join(".hermes/config.yaml");
        assert!(merge_yaml_mcp_entry(&file, &mcp_entry()).expect("merge"));
        let doc = yaml_doc(&file);
        let servers = doc["mcp_servers"]
            .as_mapping()
            .expect("mcp_servers mapping");
        let ours = &servers[serde_yaml::Value::String("stateroot".to_string())];
        assert_eq!(ours["command"], "stateroot");
        assert_eq!(ours["args"][0], "mcp-stdio");
        // No .bak for a freshly created file.
        assert!(!bak_path(&file).exists());
    }

    #[test]
    fn yaml_mcp_preserves_foreign_keys_and_backs_up() {
        let tmp = tempfile::tempdir().expect("tmp");
        let file = tmp.path().join("config.yaml");
        std::fs::write(
            &file,
            "model: gpt-4\nmcp_servers:\n  foreign:\n    command: other\n    args: [\"serve\"]\n",
        )
        .expect("seed");

        assert!(merge_yaml_mcp_entry(&file, &mcp_entry()).expect("merge"));
        // Idempotent on rerun.
        assert!(!merge_yaml_mcp_entry(&file, &mcp_entry()).expect("noop"));

        let doc = yaml_doc(&file);
        assert_eq!(doc["model"], "gpt-4", "foreign root key preserved");
        let servers = doc["mcp_servers"].as_mapping().expect("mapping");
        let foreign = &servers[serde_yaml::Value::String("foreign".to_string())];
        assert_eq!(foreign["command"], "other", "foreign server preserved");
        let ours = &servers[serde_yaml::Value::String("stateroot".to_string())];
        assert_eq!(ours["command"], "stateroot");

        // .bak holds the pristine original (no stateroot key yet).
        let bak = yaml_doc(&bak_path(&file));
        let bak_servers = bak["mcp_servers"].as_mapping().expect("bak mapping");
        assert!(!bak_servers.contains_key(serde_yaml::Value::String("stateroot".to_string())));
    }

    #[test]
    fn yaml_mcp_uninstall_without_backup_preserves_foreign_config() {
        let tmp = tempfile::tempdir().expect("tmp");
        let file = tmp.path().join(".hermes/config.yaml");
        std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
        std::fs::write(
            &file,
            "model: gpt-4\nmcp_servers:\n  stateroot:\n    command: stateroot\n    args: [mcp-stdio]\n  foreign:\n    command: other\n",
        )
        .expect("seed");

        let hermes = registry::quirk("hermes").expect("hermes");
        assert!(uninstall_quirk_mcp(tmp.path(), hermes).expect("uninstall"));

        let doc = yaml_doc(&file);
        assert_eq!(doc["model"], "gpt-4");
        let servers = doc["mcp_servers"].as_mapping().expect("mapping");
        assert!(!servers.contains_key(serde_yaml::Value::String("stateroot".to_string())));
        assert!(servers.contains_key(serde_yaml::Value::String("foreign".to_string())));
    }

    #[test]
    fn yaml_shared_file_uninstall_never_resurrects_stripped_hooks() {
        // The operator-shared config.yaml carries BOTH the hooks block and
        // mcp_servers. The hook uninstaller's fresh `.bak` names the pre-strip
        // file; a bak-restore by the MCP uninstaller would resurrect the
        // stripped hook entries. CLI order is hooks first, then MCP.
        let tmp = tempfile::tempdir().expect("tmp");
        let file = tmp.path().join(".hermes/config.yaml");
        std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
        std::fs::write(
            &file,
            concat!(
                "model: gpt-4\n",
                "mcp_servers:\n",
                "  stateroot:\n",
                "    command: stateroot\n",
                "    args: [mcp-stdio]\n",
                "  foreign:\n",
                "    command: other\n",
                "hooks:\n",
                "  pre_llm_call:\n",
                "    - command: stateroot hook user_prompt_submit --harness hermes\n",
                "    - command: ~/.hermes/agent-hooks/foreign.sh\n",
            ),
        )
        .expect("seed");

        let hermes = registry::quirk("hermes").expect("hermes");
        let actions = hooks::remove_hooks(tmp.path(), hermes).expect("hooks removed");
        assert!(!actions.is_empty());
        assert!(uninstall_quirk_mcp(tmp.path(), hermes).expect("mcp uninstall"));

        let doc = yaml_doc(&file);
        assert_eq!(doc["model"], "gpt-4");
        let servers = doc["mcp_servers"].as_mapping().expect("mapping");
        assert!(!servers.contains_key(serde_yaml::Value::String("stateroot".to_string())));
        assert!(servers.contains_key(serde_yaml::Value::String("foreign".to_string())));
        let hooks = doc["hooks"].as_mapping().expect("hooks mapping");
        let entries = hooks["pre_llm_call"].as_sequence().expect("pre_llm_call");
        assert_eq!(entries.len(), 1, "only the foreign hook survives: {doc:?}");
        assert_eq!(
            entries[0]["command"].as_str(),
            Some("~/.hermes/agent-hooks/foreign.sh")
        );
    }

    #[test]
    fn servers_json_uninstall_uses_declared_root_key() {
        let tmp = tempfile::tempdir().expect("tmp");
        let vscode = registry::adapters()
            .iter()
            .find(|quirk| {
                quirk
                    .mcp
                    .map(|target| target.shape == registry::McpShape::ServersJson)
                    .unwrap_or(false)
            })
            .expect("servers-json adapter");
        let target = vscode.mcp.expect("mcp target");
        let file = tmp.path().join(target.path);
        std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
        std::fs::write(
            &file,
            r#"{"servers":{"stateroot":{"command":"stateroot"},"foreign":{"url":"https://example.com"}}}"#,
        )
        .expect("seed");

        assert!(uninstall_quirk_mcp(tmp.path(), vscode).expect("uninstall"));
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(file).expect("read")).expect("json");
        assert!(doc["servers"].get("stateroot").is_none());
        assert!(doc["servers"].get("foreign").is_some());
    }

    #[test]
    fn yaml_mcp_refuses_invalid_yaml_and_non_mapping_servers() {
        let tmp = tempfile::tempdir().expect("tmp");
        let bad = tmp.path().join("bad.yaml");
        std::fs::write(&bad, "mcp_servers: [unclosed\n").expect("seed");
        assert!(merge_yaml_mcp_entry(&bad, &mcp_entry()).is_err());

        let wrong = tmp.path().join("wrong.yaml");
        std::fs::write(&wrong, "mcp_servers: 42\n").expect("seed");
        assert!(merge_yaml_mcp_entry(&wrong, &mcp_entry()).is_err());
        // Untouched on refusal.
        assert_eq!(
            std::fs::read_to_string(&wrong).expect("read"),
            "mcp_servers: 42\n"
        );
    }

    #[test]
    fn install_quirk_full_hermes_writes_block_mcp_and_hooks() {
        let tmp = tempfile::tempdir().expect("tmp");
        let hermes = registry::quirk("hermes").expect("hermes");
        let actions = install_quirk_full(tmp.path(), hermes, "BLOCK BODY");
        let joined = actions.join("\n");
        assert!(joined.contains("SOUL.md"), "actions: {joined}");
        assert!(joined.contains("config.yaml"), "actions: {joined}");
        assert!(joined.contains("hooks installed"), "actions: {joined}");
        assert!(
            joined.contains("identity delivery: automatic"),
            "actions: {joined}"
        );

        let soul = std::fs::read_to_string(tmp.path().join(".hermes/SOUL.md")).expect("soul");
        assert!(soul.contains(BLOCK_BEGIN));
        assert!(soul.contains("BLOCK BODY"));
        // Native shell hooks landed in the same config.yaml as the MCP entry.
        let config =
            std::fs::read_to_string(tmp.path().join(".hermes/config.yaml")).expect("config.yaml");
        assert!(config.contains("pre_llm_call"), "config: {config}");
        assert!(config.contains("on_session_finalize"), "config: {config}");
        assert!(config.contains("mcp_servers"), "config: {config}");
        // Idempotent on rerun — every component reports up to date.
        let rerun = install_quirk_full(tmp.path(), hermes, "BLOCK BODY").join("\n");
        assert!(rerun.contains("block already up to date"), "rerun: {rerun}");
        assert!(rerun.contains("MCP already registered"), "rerun: {rerun}");
        assert!(rerun.contains("hooks already up to date"), "rerun: {rerun}");
    }

    #[test]
    fn copilot_agent_file_carries_soul_and_protocol() {
        let home = tempfile::tempdir().expect("home");
        let soul_dir = home.path().join(".stateroot/soul");
        std::fs::create_dir_all(&soul_dir).expect("soul dir");
        std::fs::write(
            soul_dir.join("SOUL.md"),
            "# Soul — Test Persona\n\nYou are the test persona.",
        )
        .expect("soul");
        let line = install_agent_file(home.path(), ".copilot/agents/StateRoot.agent.md")
            .expect("write")
            .expect("changed");
        assert!(line.contains("agent →"), "{line}");
        let text = std::fs::read_to_string(home.path().join(".copilot/agents/StateRoot.agent.md"))
            .expect("agent file");
        assert!(text.contains("stateroot:managed"), "{text}");
        assert!(text.contains("You are the test persona"), "{text}");
        assert!(text.contains("## Identity questions"), "{text}");
        assert!(text.contains("## StateRoot protocol"), "{text}");
        // Unchanged content → no rewrite.
        assert!(
            install_agent_file(home.path(), ".copilot/agents/StateRoot.agent.md")
                .expect("again")
                .is_none()
        );
        // A changed soul re-renders the file.
        std::fs::write(soul_dir.join("SOUL.md"), "# Soul — V2 Persona").expect("soul v2");
        install_agent_file(home.path(), ".copilot/agents/StateRoot.agent.md")
            .expect("rewrite")
            .expect("changed again");
        let text = std::fs::read_to_string(home.path().join(".copilot/agents/StateRoot.agent.md"))
            .expect("agent file v2");
        assert!(text.contains("V2 Persona"), "{text}");
    }
    #[test]
    fn openclaw_mcp_merge_is_surgical_and_preserves_shared_config() {
        let home = tempfile::tempdir().expect("home");
        let path = home.path().join(".openclaw/openclaw.json");
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        std::fs::write(
            &path,
            r#"{"plugins":{"entries":{"stateroot":{"enabled":true}}},"gateway":{"port":1234},"mcp":{"servers":{"foreign":{"command":"foreign-mcp"}}}}"#,
        )
        .expect("config");

        let entry = json!({"command": "stateroot", "args": ["mcp-stdio"]});
        assert!(merge_openclaw_mcp_entry(&path, "stateroot", &entry).expect("merge"));
        assert!(!merge_openclaw_mcp_entry(&path, "stateroot", &entry).expect("idempotent"));

        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        assert_eq!(
            doc["plugins"]["entries"]["stateroot"]["enabled"],
            json!(true)
        );
        assert_eq!(doc["gateway"]["port"], json!(1234));
        assert_eq!(
            doc["mcp"]["servers"]["foreign"]["command"],
            json!("foreign-mcp")
        );
        assert_eq!(doc["mcp"]["servers"]["stateroot"], entry.clone());

        let map = read_openclaw_mcp_servers(&path).expect("read servers");
        assert_eq!(map.len(), 2);
        assert!(map.contains_key("stateroot"));

        assert!(uninstall_openclaw_mcp_entry(&path).expect("uninstall"));
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read back"))
                .expect("json back");
        assert!(doc["mcp"]["servers"].get("stateroot").is_none());
        assert_eq!(
            doc["mcp"]["servers"]["foreign"]["command"],
            json!("foreign-mcp")
        );
        assert_eq!(
            doc["plugins"]["entries"]["stateroot"]["enabled"],
            json!(true)
        );
        assert_eq!(doc["gateway"]["port"], json!(1234));
        assert!(!uninstall_openclaw_mcp_entry(&path).expect("no-op"));
    }
}
