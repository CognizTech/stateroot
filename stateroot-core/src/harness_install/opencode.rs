//! OpenCode's V1 MCP format is also accepted by V2. Keep the existing
//! format when editing instead of migrating unrelated OpenCode settings.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use super::{bak_path, io_err, mcp_entry, HarnessError};

const CONFIG: &str = ".config/opencode/opencode.json";

/// Native overrides are scoped to the process's real home. A caller that
/// supplies an isolated home must never read or write the host's OpenCode files.
pub(crate) fn native_override(home: &Path, name: &str) -> Option<OsString> {
    let value = std::env::var_os(name).filter(|value| !value.is_empty())?;
    let native_home = super::native_home_dir().ok()?;
    (home == native_home
        || crate::path_identity::same_directory(home, &native_home).unwrap_or(false))
    .then_some(value)
}

pub(super) fn resolve_path(home: &Path, rel: &str) -> PathBuf {
    let root = native_override(home, "XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|root| root.is_absolute())
        .unwrap_or_else(|| home.join(".config"))
        .join("opencode");
    if rel == CONFIG {
        if let Some(config) = native_override(home, "OPENCODE_CONFIG") {
            return PathBuf::from(config);
        }
        let jsonc = root.join("opencode.jsonc");
        if jsonc.is_file() {
            return jsonc;
        }
    }
    match rel.strip_prefix(".config/opencode") {
        Some("") => root,
        Some(suffix) => root.join(suffix.trim_start_matches('/')),
        None => home.join(rel),
    }
}

pub(super) fn path_candidates(home: &Path, rel: &str) -> Vec<PathBuf> {
    let mut paths = vec![resolve_path(home, rel), home.join(rel)];
    if rel == CONFIG {
        let root = resolve_path(home, ".config/opencode");
        paths.extend([
            root.join("opencode.json"),
            root.join("opencode.jsonc"),
            home.join(".config/opencode/opencode.jsonc"),
        ]);
    }
    let mut seen = std::collections::HashSet::new();
    paths.retain(|path| seen.insert(path.clone()));
    paths
}

fn load(path: &Path) -> Result<Value, HarnessError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(json!({})),
        Err(err) => return Err(io_err(path)(err)),
    };
    if text.trim().is_empty() {
        return Ok(json!({}));
    }
    let doc = serde_json::from_str(&text).or_else(|_| {
        serde_json::from_str(&super::super::openclaw_identity::strip_json_comments(&text))
    })?;
    if !Value::is_object(&doc) {
        return Err(HarnessError::Invalid(format!(
            "{}: OpenCode config must be an object",
            path.display()
        )));
    }
    Ok(doc)
}

fn native_v2(doc: &Value) -> bool {
    doc.pointer("/mcp/servers")
        .is_some_and(|servers| servers.get("type").and_then(Value::as_str).is_none())
}

fn servers(doc: &Value) -> Option<&Map<String, Value>> {
    if native_v2(doc) {
        doc.pointer("/mcp/servers")?.as_object()
    } else {
        doc.get("mcp")?.as_object()
    }
}

fn ensure_object<'a>(
    doc: &'a mut Map<String, Value>,
    key: &str,
) -> Result<&'a mut Map<String, Value>, HarnessError> {
    doc.entry(key)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| {
            HarnessError::Invalid(format!("OpenCode config field `{key}` must be an object"))
        })
}

fn servers_mut(doc: &mut Value) -> Result<&mut Map<String, Value>, HarnessError> {
    let v2 = native_v2(doc);
    let mcp = ensure_object(doc.as_object_mut().expect("validated config"), "mcp")?;
    if v2 {
        ensure_object(mcp, "servers")
    } else {
        Ok(mcp)
    }
}

fn save(path: &Path, before: &Value, after: &Value) -> Result<bool, HarnessError> {
    if before == after {
        return Ok(false);
    }
    let backup = bak_path(path);
    if path.is_file() && !backup.exists() {
        std::fs::copy(path, &backup).map_err(io_err(&backup))?;
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(io_err(parent))?;
    }
    crate::safe_io::atomic_replace_json(path, after).map_err(io_err(path))?;
    Ok(true)
}

fn managed(entry: &Value) -> bool {
    entry["type"] == "local" && entry["command"] == json!(["stateroot", "mcp-stdio"])
}

pub(super) fn mcp_configured(path: &Path) -> Result<bool, HarnessError> {
    let doc = load(path)?;
    Ok(servers(&doc)
        .and_then(|servers| servers.get("stateroot"))
        .is_some_and(|entry| {
            managed(entry) && entry["disabled"] != true && entry["enabled"] != false
        }))
}

fn remove_legacy_entry(doc: &mut Value) {
    if let Some(legacy) = doc.get_mut("mcpServers").and_then(Value::as_object_mut) {
        if legacy.get("stateroot") == Some(&mcp_entry()) {
            legacy.remove("stateroot");
            if legacy.is_empty() {
                doc.as_object_mut()
                    .expect("validated config")
                    .remove("mcpServers");
            }
        }
    }
}

pub(super) fn install_mcp(path: &Path) -> Result<bool, HarnessError> {
    let before = load(path)?;
    let mut doc = before.clone();
    let servers = servers_mut(&mut doc)?;
    if let Some(entry) = servers.get("stateroot") {
        if !managed(entry) {
            return Err(HarnessError::Invalid(format!(
                "{}: OpenCode already has a custom server named stateroot",
                path.display()
            )));
        }
    } else {
        servers.insert(
            "stateroot".into(),
            json!({"type": "local", "command": ["stateroot", "mcp-stdio"]}),
        );
    }
    remove_legacy_entry(&mut doc);
    save(path, &before, &doc)
}

pub(super) fn uninstall_mcp(path: &Path) -> Result<bool, HarnessError> {
    let before = load(path)?;
    let mut doc = before.clone();
    if servers(&doc)
        .and_then(|servers| servers.get("stateroot"))
        .is_some_and(managed)
    {
        servers_mut(&mut doc)?.remove("stateroot");
    }
    remove_legacy_entry(&mut doc);
    save(path, &before, &doc)
}

pub(crate) fn read_servers(path: &Path) -> Result<Map<String, Value>, HarnessError> {
    let doc = load(path)?;
    let mut out = servers(&doc).cloned().unwrap_or_default();
    out.retain(|_, entry| {
        let Some(entry) = entry.as_object_mut() else {
            return false;
        };
        match entry.get("type").and_then(Value::as_str) {
            Some("local") => {
                let Some(command) = entry.remove("command") else {
                    return false;
                };
                let Some((bin, args)) = command.as_array().and_then(|argv| argv.split_first())
                else {
                    return false;
                };
                if !bin.is_string() || !args.iter().all(Value::is_string) {
                    return false;
                }
                entry.remove("type");
                entry.insert("command".into(), bin.clone());
                entry.insert("args".into(), json!(args));
            }
            Some("remote") => {
                entry.insert("type".into(), json!("streamable-http"));
            }
            _ => return false,
        }
        if entry.remove("disabled") == Some(json!(true)) {
            entry.insert("enabled".into(), json!(false));
        }
        if let Some(environment) = entry.remove("environment") {
            entry.insert("env".into(), environment);
        }
        true
    });
    Ok(out)
}

pub(crate) fn write_server(path: &Path, name: &str, entry: &Value) -> Result<bool, HarnessError> {
    let before = load(path)?;
    let mut doc = before.clone();
    let mut value = if let Some(bin) = entry["command"].as_str() {
        let mut argv = vec![json!(bin)];
        if let Some(args) = entry["args"].as_array() {
            argv.extend_from_slice(args);
        }
        json!({"type": "local", "command": argv})
    } else if let Some(url) = entry["url"].as_str() {
        json!({"type": "remote", "url": url})
    } else {
        return Err(HarnessError::Invalid(
            "OpenCode MCP requires a command or URL".into(),
        ));
    };
    // Switching the stdio launcher must preserve native options that have no
    // canonical equivalent, including per-server timeouts and client policy.
    if let Some(current) = servers(&before).and_then(|m| m.get(name)) {
        if current["type"] == "local"
            && value["type"] == "local"
            && (current["command"][1] == "mcp-proxy" || value["command"][1] == "mcp-proxy")
        {
            let mut preserved = current.clone();
            preserved["command"] = value["command"].take();
            value = preserved;
        }
    }
    for (key, native) in [
        ("headers", "headers"),
        ("env", "environment"),
        ("oauth", "oauth"),
    ] {
        if let Some(field) = entry.get(key) {
            value[native] = field.clone();
        }
    }
    if entry["enabled"] == false {
        if native_v2(&doc) {
            value["disabled"] = json!(true);
        } else {
            value["enabled"] = json!(false);
        }
    }
    servers_mut(&mut doc)?.insert(name.into(), value);
    save(path, &before, &doc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_mcp_migrates_only_the_managed_entry_and_round_trips_native_servers() {
        let home = tempfile::tempdir().unwrap();
        for v2 in [false, true] {
            let path = home.path().join(format!("opencode-{v2}.jsonc"));
            let mcp = if v2 { r#""mcp":{"servers":{}},"# } else { "" };
            let initial = format!(
                r#"{{ /* retain original in backup */ {mcp}
                    "model": "provider/name,}}",
                    "mcpServers": {{"stateroot": {{}}, "foreign": {{"command":"tool"}}}},
                }}"#,
            )
            .replace(
                r#""stateroot": {}"#,
                &format!(r#""stateroot": {}"#, mcp_entry()),
            );
            std::fs::write(&path, &initial).unwrap();
            assert!(!mcp_configured(&path).unwrap());
            assert!(install_mcp(&path).unwrap());
            assert!(!install_mcp(&path).unwrap());
            assert!(mcp_configured(&path).unwrap());
            let entry = json!({"command": "node", "args": ["some server.js"], "env": {"EXAMPLE": "yes"}, "enabled": false});
            assert!(write_server(&path, "demo", &entry).unwrap());
            assert_eq!(read_servers(&path).unwrap()["demo"], entry);
            assert!(uninstall_mcp(&path).unwrap());
            assert!(!mcp_configured(&path).unwrap());
            let saved = load(&path).unwrap();
            assert_eq!(saved["model"], "provider/name,}");
            assert_eq!(saved["mcpServers"], json!({"foreign":{"command":"tool"}}));
            assert_eq!(native_v2(&saved), v2);
            assert_eq!(std::fs::read_to_string(bak_path(&path)).unwrap(), initial);
        }
    }
}
