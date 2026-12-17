//! Tool profiles describe a call, never verified filesystem state. Only
//! recognized file operations contribute paths to capture exclusions.
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;

fn text<'a>(value: &'a Value, field: &str) -> Result<&'a str> {
    value[field]
        .as_str()
        .with_context(|| format!("invalid tool profile {field}"))
}

fn path<'a>(op: &'a Value, key: &str) -> Result<&'a str> {
    let raw = text(op, key)?;
    super::plugin_binding::require_absolute(std::path::Path::new(raw))?;
    Ok(raw)
}

pub(super) fn file_paths(event: &Value) -> Result<Vec<&str>> {
    let mut paths = Vec::new();
    let Some(profile) = event.get("tool_profile") else {
        return Ok(paths);
    };
    let name = text(profile, "name")?;
    let input = &profile["input"];
    match name {
        "file.read" => paths.push(path(input, "path")?),
        "file.modify" => {
            let ops = input["operations"]
                .as_array()
                .filter(|ops| !ops.is_empty())
                .context("missing file operations")?;
            for op in ops {
                match text(op, "kind")? {
                    "edit" | "write" | "delete" => paths.push(path(op, "path")?),
                    "move" => {
                        paths.push(path(op, "from")?);
                        paths.push(path(op, "to")?);
                    }
                    _ => bail!("unknown file operation"),
                }
            }
        }
        "shell" => {
            text(input, "command")?;
        }
        "mcp" => {
            text(input, "name")?;
            ensure!(input["arguments"].is_object(), "invalid MCP arguments");
        }
        "web.fetch" => ensure!(!text(input, "url")?.is_empty(), "empty URL"),
        "web.search" => ensure!(
            input["queries"]
                .as_array()
                .is_some_and(|q| !q.is_empty() && q.iter().all(Value::is_string)),
            "invalid queries"
        ),
        _ => return Ok(paths), // Future profiles are opaque. Preserve their native fields.
    }
    if event["hook_event_name"] == "PostToolUse" {
        let result = &profile["result"];
        ensure!(result.is_object(), "missing tool profile result");
        match name {
            "shell" => {
                text(result, "output")?;
                ensure!(result["exit_code"].is_i64(), "invalid shell exit code");
            }
            "file.read" | "file.modify" | "web.search" if result.get("error").is_some() => {
                text(result, "error")?;
            }
            "web.search" => {
                for item in result["items"]
                    .as_array()
                    .context("missing search results")?
                {
                    text(item, "title")?;
                    ensure!(!text(item, "url")?.is_empty(), "empty search URL");
                }
            }
            "web.fetch" | "file.read" => {
                if name == "web.fetch" {
                    ensure!(
                        result["status_code"]
                            .as_u64()
                            .is_some_and(|n| (100..=599).contains(&n)),
                        "invalid HTTP status"
                    );
                }
                for item in result["content"].as_array().context("missing content")? {
                    match text(item, "type")? {
                        "text" => {
                            text(item, "text")?;
                        }
                        "binary" => {
                            text(item, "data")?;
                            ensure!(!text(item, "media_type")?.is_empty(), "missing media type");
                        }
                        _ => {} // Future block types have no interpreted meaning.
                    }
                }
            }
            _ => {}
        }
    }
    Ok(paths)
}

#[test]
fn every_move_endpoint_participates_and_future_profiles_stay_opaque() {
    use serde_json::json;
    let mut row = json!({"hook_event_name":"PostToolUse","tool_profile":{"name":"file.modify","input":{"operations":[
        {"kind":"move","from":"/a","to":"C:/b"},{"kind":"delete","path":"/c"}]},"result":{}}});
    assert_eq!(file_paths(&row).unwrap().len(), 3);
    row["tool_profile"]["input"]["operations"][0]["to"] = json!("relative");
    assert!(file_paths(&row).is_err());
    row["tool_profile"]["name"] = json!("future.operation");
    assert!(file_paths(&row).unwrap().is_empty());
}
