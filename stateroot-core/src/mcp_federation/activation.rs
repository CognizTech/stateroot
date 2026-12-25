//! Setup must respect the selected harnesses. Change only existing launchers
//! here. Discovery, collision resolution and distribution belong to sync.
use super::*;

const PROXY_COMMAND: &str = "stateroot";
const PROXY_SUBCOMMAND: &str = "mcp-proxy";
const PROXY_MODE_FULL: &str = "full";

pub fn mcp_mode_full() -> bool {
    std::env::var("STATEROOT_MCP_MODE")
        .map(|value| value.trim().eq_ignore_ascii_case(PROXY_MODE_FULL))
        .unwrap_or(false)
}

fn is_stateroot_command(command: &str) -> bool {
    let trimmed = command.trim();
    let name = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    name.eq_ignore_ascii_case(PROXY_COMMAND) || name.eq_ignore_ascii_case("stateroot.exe")
}

/// Wrap an eligible stdio MCP entry in StateRoot's compact proxy form.
/// Returns `None` when the entry must stay native: non-stdio transports,
/// reserved product bridges, entries already invoking StateRoot, or malformed
/// command/args shapes. Never nests wrappers and preserves every other field.
pub(super) fn wrap(name: &str, entry: &Value) -> Option<Value> {
    if name.is_empty()
        || name.starts_with('-')
        || is_reserved_mcp_key(name)
        || entry.get("url").is_some()
    {
        return None;
    }
    let object = entry.as_object()?;
    let command = object.get("command").and_then(Value::as_str)?;
    if command.trim().is_empty() || is_stateroot_command(command) {
        return None;
    }
    if classify_mcp_transport(entry) != TransportHint::Stdio {
        return None;
    }
    let args = object.get("args");
    if let Some(args) = args {
        let array = args.as_array()?;
        if !array.iter().all(Value::is_string) {
            return None;
        }
        if array.first().and_then(Value::as_str) == Some(PROXY_SUBCOMMAND) {
            return None;
        }
    }
    let mut wrapped = object.clone();
    let mut proxy_args = vec![json!(PROXY_SUBCOMMAND), json!(name)];
    match args.and_then(Value::as_array) {
        Some(original_args) => {
            proxy_args.push(json!("--"));
            proxy_args.push(json!(command));
            proxy_args.extend(original_args.iter().cloned());
        }
        None => {
            // Preserve the distinction between an absent `args` field and an
            // explicit empty args array across a skip/unwrap round trip.
            proxy_args.push(json!("--no-args"));
            proxy_args.push(json!("--"));
            proxy_args.push(json!(command));
        }
    }
    wrapped.insert("command".to_string(), json!(PROXY_COMMAND));
    wrapped.insert("args".to_string(), Value::Array(proxy_args));
    Some(Value::Object(wrapped))
}

/// Reverse a wrapper produced by [`wrap`]. Only an exact wrapper
/// for `name` is recognized; mismatched names and malformed args stay foreign.
pub(super) fn native(name: &str, entry: &Value) -> Option<Value> {
    if name.is_empty()
        || name.starts_with('-')
        || is_reserved_mcp_key(name)
        || entry.get("url").is_some()
    {
        return None;
    }
    let object = entry.as_object()?;
    if object.get("command").and_then(Value::as_str) != Some(PROXY_COMMAND) {
        return None;
    }
    let args = object.get("args")?.as_array()?;
    if args.first().and_then(Value::as_str) != Some(PROXY_SUBCOMMAND)
        || args.get(1).and_then(Value::as_str) != Some(name)
    {
        return None;
    }
    let mut original = object.clone();
    match args.get(2).and_then(Value::as_str)? {
        "--no-args" => {
            if args.len() != 5 || args.get(3).and_then(Value::as_str) != Some("--") {
                return None;
            }
            let command = args.get(4).and_then(Value::as_str)?;
            if command.trim().is_empty() || is_stateroot_command(command) {
                return None;
            }
            original.remove("args");
            original.insert("command".to_string(), json!(command));
        }
        "--" => {
            if args.len() < 4 {
                return None;
            }
            let command = args.get(3).and_then(Value::as_str)?;
            if command.trim().is_empty() || is_stateroot_command(command) {
                return None;
            }
            let original_args = &args[4..];
            if !original_args.iter().all(Value::is_string) {
                return None;
            }
            original.insert("command".to_string(), json!(command));
            original.insert("args".to_string(), Value::Array(original_args.to_vec()));
        }
        _ => return None,
    }
    let native = Value::Object(original);
    (wrap(name, &native).as_ref() == Some(entry)).then_some(native)
}

/// Existing global entries only. Do not grant a newly installed harness
/// access to another harness's tools just because it was selected in setup.
pub fn optimize_installed(home: &Path, selected: &[String]) -> Result<usize, String> {
    let selected: Vec<_> = selected.iter().map(|h| normalize_harness(h)).collect();
    change_existing(home, None, Some(&selected), !mcp_mode_full())
}

/// With a checkout, only restore that checkout's launchers. Removing one
/// project must not affect another project's global configuration.
pub fn restore_proxies(home: &Path, project: Option<&Path>) -> Result<usize, String> {
    change_existing(home, project, None, false)
}

/// Reverse only the launchers owned by integrations the user disabled.
pub fn restore_excluded(home: &Path, excluded: &[String]) -> Result<usize, String> {
    let ids: Vec<_> = excluded.iter().map(|h| normalize_harness(h)).collect();
    change_existing(home, None, Some(&ids), false)
}

fn change_existing(
    home: &Path,
    project: Option<&Path>,
    selected: Option<&[String]>,
    compact: bool,
) -> Result<usize, String> {
    let mut count = 0;

    for (harness, scope, path, target) in collect_targets(home, project)? {
        if (scope == "project") != project.is_some()
            || is_cloud_projection_harness(&harness)
            || selected.is_some_and(|ids| !ids.contains(&harness))
            || !path.is_file()
        {
            continue;
        }
        let entries = match read_servers(&path, &target.shape) {
            Ok(entries) => entries,
            Err(error) => {
                tracing::warn!("MCP config unavailable: {error}");
                continue;
            }
        };
        for (name, entry) in entries {
            if is_reserved_mcp_key(&name)
                || (target.shape == "cordis"
                    && !harness_install::dsh::pooled_mcp_owned(&path, &name))
            {
                continue;
            }
            let replacement = if compact {
                wrap(&name, &entry)
            } else {
                native(&name, &entry)
            };
            if let Some(replacement) = replacement {
                count += usize::from(write_server(&path, &target.shape, &name, &replacement)?);
            }
        }
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installed_launchers_keep_identity_scope_and_native_fields() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path();
        let project = home.join("app");
        let claude = home.join(".claude.json");
        let cursor = home.join(".cursor/mcp.json");
        let opencode = home.join(".config/opencode/opencode.json");
        let project_mcp = project.join(".mcp.json");
        let original = json!({"command":"program with spaces","args":["--actor","nested","--","--help"],"cwd":"work","env":{"LANG":"C"},"disabled":false,"allow":["read"]});
        let config = json!({"other":{"keep":true},"mcpServers":{"docs":original,
            "empty":{"command":"other","args":[]},"absent":{"command":"program"},
            "stateroot":{"command":"stateroot","args":["mcp-stdio"]},
            "remote":{"url":"https://example.org/mcp","type":"http"}}});
        for file in [&claude, &cursor, &project_mcp] {
            crate::safe_io::atomic_replace_json(file, &config).unwrap();
        }
        let native_oc = json!({"mcp":{"test":{"type":"local","command":["native","arg"],"timeout":12345,"enabled":true}}});
        crate::safe_io::atomic_replace_json(&opencode, &native_oc).unwrap();
        let selected = vec!["claude-code".into(), "opencode".into()];
        let read = |path: &Path| serde_json::from_slice::<Value>(&fs::read(path).unwrap()).unwrap();
        assert_eq!(optimize_installed(home, &selected).unwrap(), 4);
        assert_eq!(optimize_installed(home, &selected).unwrap(), 0);
        let contents = read(&claude);
        let map = &contents["mcpServers"];
        assert_eq!(native("docs", &map["docs"]).unwrap(), original);
        assert!(native("other", &map["docs"]).is_none());
        assert!(wrap("docs", &map["docs"]).is_none());
        assert_eq!(map["remote"], config["mcpServers"]["remote"]);
        assert_eq!(map["stateroot"], config["mcpServers"]["stateroot"]);
        assert_eq!(read(&opencode)["mcp"]["test"]["timeout"], 12345);
        assert_eq!(read(&cursor), config);
        assert_eq!(read(&project_mcp), config);
        let sources = discover_all(Some(home), None).unwrap();
        assert!(sources
            .iter()
            .filter(|s| s.name == "docs")
            .all(|s| s.entry == original));
        assert_eq!(restore_proxies(home, Some(&project)).unwrap(), 0);
        assert_eq!(read(&claude), contents);
        assert_eq!(restore_proxies(home, None).unwrap(), 4);
        assert_eq!(read(&claude), config);
        assert_eq!(read(&opencode), native_oc);
        assert_eq!(restore_proxies(home, None).unwrap(), 0);
    }
}
