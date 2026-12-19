//! Keep native tool identities and the original call arguments. The host
//! still authorizes each exact operation. Only schema lookup is synthetic.
use super::{mcp_code, mcp_usage};
use serde_json::{json, Value};
use std::path::Path;

const LOOKUP: &str = "sr_schema";
const FILTER: &str = "sr_code";

pub(super) fn enabled() -> bool {
    !stateroot_core::mcp_federation::mcp_mode_full()
}

pub(super) struct Catalog {
    definitions: Vec<Value>,
    native: bool,
    pub usage: mcp_usage::Recorder,
}

pub(super) struct Call {
    definition: Value,
    filter: Option<String>,
}

impl Call {
    pub fn finish(
        self,
        usage: &mut mcp_usage::Recorder,
        server: &str,
        caller: &str,
        reply: &mut Value,
    ) {
        let success = reply.get("result").is_some() && reply["result"]["isError"] != true;
        if let Err(e) = usage.record(server, &self.definition, caller, success) {
            tracing::warn!("MCP usage unavailable: {e}");
        }
        if success {
            if let Some(code) = self.filter {
                mcp_code::filter(&mut reply["result"], &code);
            }
        }
    }
}

fn response(id: &Value, text: String, failed: bool) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":{"isError":failed,"content":[{"type":"text","text":text}]}})
}

fn lookup_tool() -> Value {
    json!({
        "name":LOOKUP,
        "description":"Get full schema by exact tool name, or omit for prior usage. Optional sr_code filters a successful result with Rhai (data = JSON).",
        "inputSchema":{"type":"object","properties":{"tool":{"type":"string"}}},
        "annotations":{"readOnlyHint":true}
    })
}

fn can_filter(def: &Value) -> bool {
    let schema = &def["inputSchema"];
    simple(schema)
        && schema["properties"].get(FILTER).is_none()
        && schema["additionalProperties"] != true
        && def.get("outputSchema").is_none()
}

fn simple(schema: &Value) -> bool {
    schema["type"] == "object"
        && ["$ref", "oneOf", "anyOf", "allOf", "patternProperties"]
            .iter()
            .all(|k| schema.get(k).is_none())
}

fn thin(def: &Value) -> Value {
    let mut view = def.clone();
    let schema = &def["inputSchema"];
    if !simple(schema) {
        return view;
    }
    if let Some(map) = view.as_object_mut() {
        map.remove("description");
    }
    let mut properties = serde_json::Map::new();
    if let Some(fields) = schema["properties"].as_object() {
        for (name, field) in fields {
            let mut hint = json!({});
            if let Some(kind) = field.get("type") {
                hint["type"] = kind.clone();
                if kind == "array" {
                    hint["items"] = json!({});
                }
            }
            if let Some(choices) = field.get("enum").filter(|v| v.to_string().len() <= 72) {
                hint["enum"] = choices.clone();
            }
            properties.insert(name.clone(), hint);
        }
    }
    if can_filter(def) {
        properties.insert(FILTER.into(), json!({"type":"string"}));
    }
    let mut input = json!({"type":"object","properties":properties});
    if let Some(required) = schema.get("required") {
        input["required"] = required.clone();
    }
    view["inputSchema"] = input;
    view
}

impl Catalog {
    pub fn new(project: &Path) -> Self {
        Self {
            definitions: Vec::new(),
            native: false,
            usage: mcp_usage::Recorder::new(project),
        }
    }
    pub fn clear(&mut self) {
        self.definitions.clear();
        self.native = false;
    }

    pub fn passthrough(&mut self) {
        self.clear();
        self.native = true;
    }

    /// The product bridge owns its definitions. Keep every description and
    /// schema constraint intact, even on hosts that load all tools eagerly.
    pub fn advertise_stateroot(&mut self, tools: &mut Vec<Value>) {
        self.passthrough();
        if enabled() {
            self.definitions = tools.clone();
            self.native = false;
            for tool in tools.iter_mut() {
                if can_filter(tool) {
                    tool["inputSchema"]["properties"][FILTER] = json!({"type":"string"});
                }
            }
            tools.push(lookup_tool());
        }
        // Transport hint only. Keep it out of stored procedure/schema digests.
        for tool in tools {
            tool["_meta"]["anthropic/alwaysLoad"] = json!(true);
        }
    }

    /// Only external server catalogs may be shortened.
    pub fn project(&mut self, tools: &mut Vec<Value>) {
        self.passthrough();
        if !enabled()
            || tools.is_empty()
            || tools
                .iter()
                .any(|t| t["name"] == LOOKUP || !t["name"].is_string())
        {
            return;
        }
        let mut compact: Vec<_> = tools.iter().map(thin).collect();
        compact.push(lookup_tool());
        // A small catalog may cost less in its original form.
        if serde_json::to_vec(&compact).unwrap().len() < serde_json::to_vec(&tools).unwrap().len() {
            self.definitions = std::mem::replace(tools, compact);
            self.native = false;
        }
    }

    /// Ordinary calls may continue between listings. Don't guess who owns
    /// schema lookup or filter arguments when metadata is unavailable.
    pub fn begin(
        &mut self,
        project: &Path,
        server: &str,
        request: &mut Value,
    ) -> Result<Option<Call>, Value> {
        if self.native || request["method"] != "tools/call" || request.get("id").is_none() {
            return Ok(None);
        }
        let name = &request["params"]["name"];
        let has_filter = request.pointer("/params/arguments/sr_code").is_some();
        let refresh = || {
            let reason = "Refresh tools/list before using StateRoot filters or schema lookup. No tool was called.";
            response(&request["id"], json!({"error":reason}).to_string(), true)
        };
        if self.definitions.is_empty() {
            if enabled() && (name == LOOKUP || has_filter) {
                return Err(refresh());
            }
            return Ok(None);
        }
        if name == LOOKUP {
            self.usage.flush_quietly();
            let text = match request.pointer("/params/arguments/tool") {
                Some(key) => self
                    .definitions
                    .iter()
                    .find(|t| t["name"] == *key)
                    .map(Value::to_string)
                    .ok_or_else(|| "unknown tool on this server".to_owned()),
                None => mcp_usage::history(project, server, &self.definitions)
                    .and_then(|history| {
                        if server == "stateroot" {
                            Ok(
                                json!({"usage":history, "procedures":mcp_code::index(project)?})
                                    .to_string(),
                            )
                        } else {
                            Ok(history.to_string())
                        }
                    })
                    .map_err(|e| e.to_string()),
            };
            return Err(match text {
                Ok(value) => response(&request["id"], value, false),
                Err(error) => response(&request["id"], error, true),
            });
        }
        let Some(def) = self.definitions.iter().find(|t| t["name"] == *name) else {
            if has_filter {
                return Err(refresh());
            }
            return Ok(None);
        };
        let filter = if can_filter(def) {
            request["params"]
                .get_mut("arguments")
                .and_then(Value::as_object_mut)
                .and_then(|args| args.remove(FILTER))
        } else {
            None
        };
        let filter = match filter {
            None => None,
            Some(Value::String(source)) => {
                if let Err(e) = mcp_code::validate(&source) {
                    return Err(response(
                        &request["id"],
                        format!("Invalid filter, tool not executed: {e}"),
                        true,
                    ));
                }
                Some(source)
            }
            Some(_) => {
                return Err(response(
                    &request["id"],
                    "sr_code must be a Rhai string".into(),
                    true,
                ))
            }
        };
        Ok(Some(Call {
            definition: def.clone(),
            filter,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_ownership_changes_only_with_current_definitions() {
        let dir = tempfile::tempdir().unwrap();
        let mut catalog = Catalog::new(dir.path());
        let call = |catalog: &mut Catalog, args: Value| {
            let mut req =
                json!({"method":"tools/call","id":1,"params":{"name":"sample","arguments":args}});
            catalog
                .begin(dir.path(), "test", &mut req)
                .map(|_| req["params"]["arguments"].clone())
        };
        let mut def = json!({"name":"sample","description":"d".repeat(1000),"inputSchema":{"type":"object","properties":{}}});
        let args = json!({"sr_code":"data.len()"});
        for _ in 0..2 {
            assert_eq!(
                call(&mut catalog, args.clone()).unwrap_err()["result"]["isError"],
                true
            );
            assert_eq!(call(&mut catalog, json!({})).unwrap(), json!({}));
            catalog.project(&mut vec![def.clone()]);
            assert_eq!(call(&mut catalog, args.clone()).unwrap(), json!({}));
            catalog.clear();
        }
        def["inputSchema"]["properties"]["sr_code"] = json!({"type":"string"});
        catalog.project(&mut vec![def]);
        assert_eq!(call(&mut catalog, args.clone()).unwrap(), args);
    }
}
