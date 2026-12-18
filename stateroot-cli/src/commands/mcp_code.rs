//! Data-only program evaluation. The MCP filter has no host calls. Only the
//! local CLI installs tool(), using the same readers as the stdio bridge.
use super::{mcp_stdio, mcp_usage, Ctx};
use anyhow::{anyhow, ensure, Context, Result};
use rhai::{Dynamic, Engine, EvalAltResult, Scope};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use stateroot_core::{local_store, safe_io};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    io::Read,
    rc::Rc,
};

const SOURCE_LIMIT: usize = 16 * 1024;
const DATA_LIMIT: usize = 8 * 1024 * 1024;

fn engine() -> Engine {
    let mut engine = Engine::new();
    engine
        .disable_symbol("eval")
        .disable_symbol("print")
        .disable_symbol("debug")
        .set_fail_on_invalid_map_property(true)
        .set_max_operations(250_000)
        .set_max_variables(64)
        .set_max_expr_depths(32)
        .set_max_array_size(65_536)
        .set_max_map_size(65_536)
        .set_max_string_size(1024 * 1024)
        .on_print(|_| {})
        .on_debug(|_, _, _| {});
    engine
}

fn dynamic(value: &Value) -> Result<Dynamic> {
    ensure!(
        serde_json::to_vec(value)?.len() <= DATA_LIMIT,
        "Code Mode input exceeds 8 MiB"
    );
    rhai::serde::to_dynamic(value).map_err(|e| anyhow!("{e}"))
}

pub(super) fn validate(source: &str) -> Result<()> {
    ensure!(
        !source.trim().is_empty() && source.len() <= SOURCE_LIMIT,
        "expected 1-16384 bytes of Rhai"
    );
    engine()
        .compile(source)
        .map(|_| ())
        .map_err(|e| anyhow!("{e}"))
}

fn evaluate(engine: Engine, source: &str, data: &Value) -> Result<Value> {
    ensure!(
        !source.trim().is_empty() && source.len() <= SOURCE_LIMIT,
        "expected 1-16384 bytes of Rhai"
    );
    let mut scope = Scope::new();
    scope.push_dynamic("data", dynamic(data)?);
    let result = engine
        .eval_with_scope::<Dynamic>(&mut scope, source)
        .map_err(|e| anyhow!("{e}"))?;
    let value = serde_json::to_value(result)?;
    ensure!(
        serde_json::to_vec(&value)?.len() <= DATA_LIMIT,
        "Code Mode result exceeds 8 MiB"
    );
    Ok(value)
}

/// Preserve a failed tool's response verbatim. Never retry a tool after a
/// reduction error, as it may already have committed an external effect.
pub(super) fn filter(result: &mut Value, source: &str) {
    if result["isError"] == true {
        return;
    }
    let content = result["content"].as_array();
    let payload = if let Some(structured) = result.get("structuredContent") {
        structured.clone()
    } else if let Some(text) = content
        .filter(|v| v.len() == 1)
        .and_then(|v| v[0]["text"].as_str())
    {
        serde_json::from_str(text).unwrap_or_else(|_| json!(text))
    } else {
        result["content"].clone()
    };
    match evaluate(engine(), source, &payload) {
        Ok(answer) => {
            result["content"] = json!([{"type":"text","text":answer.to_string()}]);
            if let Some(map) = result.as_object_mut() {
                map.remove("structuredContent");
            }
        }
        Err(error) => {
            if let Some(parts) = result["content"].as_array_mut() {
                parts.insert(0,json!({"type":"text","text":format!("Tool succeeded. Filter failed: {error}. Original result follows. Do not repeat the operation.")}));
            }
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Procedure {
    source: String,
    tools: BTreeMap<String, String>,
}

fn load(project: &std::path::Path) -> Result<BTreeMap<String, Procedure>> {
    let path = local_store::root(project).join("local/mcp-procedures.json");
    match std::fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn index(project: &std::path::Path) -> Result<BTreeMap<String, Vec<String>>> {
    Ok(load(project)?
        .into_iter()
        .map(|(name, p)| (name, p.tools.into_keys().collect()))
        .collect())
}

pub fn procedures(ctx: &Ctx, name: Option<&str>) -> Result<()> {
    ctx.require_project()?;
    if let Some(name) = name {
        let procedure = load(&ctx.cwd)?
            .remove(name)
            .context("unknown MCP procedure")?;
        println!("{}", serde_json::to_string(&procedure)?);
    } else {
        println!("{}", serde_json::to_string(&index(&ctx.cwd)?)?);
    }
    Ok(())
}

pub(super) fn digest(tool: &Value) -> String {
    format!("{:x}", Sha256::digest(tool.to_string().as_bytes()))
}

fn read_tool(
    ctx: &Ctx,
    harness: &str,
    name: &str,
    definition: &Value,
    usage: &mut mcp_usage::Recorder,
    args: rhai::Map,
) -> Result<Dynamic> {
    // Local readers intentionally cannot write or switch the effective
    // caller to the private StateSmith route.
    ensure!(
        matches!(
            name,
            "root_inspect"
                | "root_compare"
                | "handoff_inspect"
                | "handoff_list"
                | "transition_inspect"
                | "verification_inspect"
                | "plan_graph"
                | "plan_inspect"
                | "skill_inspect"
                | "observations_list"
                | "memory_recall"
                | "wiki_show"
                | "learnings_list"
                | "learnings_show"
                | "native_session_inspect"
                | "projects_list"
                | "soul_read"
        ),
        "use the native tool for mutations"
    );
    let home = stateroot_core::harness_install::home_dir()?;
    let reply = mcp_stdio::call_tool(
        ctx,
        &home,
        harness,
        true,
        json!(1),
        name,
        &serde_json::to_value(Dynamic::from_map(args))?,
    );
    let ok = reply.get("error").is_none() && reply["result"]["isError"] != true;
    if let Err(e) = usage.record("stateroot", definition, harness, ok) {
        tracing::warn!("MCP usage unavailable: {e}");
    }
    let text = reply["result"]["content"][0]["text"]
        .as_str()
        .context("missing tool result")?;
    ensure!(ok, "{name} failed: {text}");
    dynamic(&serde_json::from_str(text)?)
}

pub async fn run(
    ctx: &Ctx,
    actor: Option<&str>,
    save: Option<String>,
    reuse: Option<String>,
    data: Option<String>,
    servers: &[String],
) -> Result<()> {
    let (source, pinned) = if let Some(name) = reuse {
        ctx.require_project()?;
        let saved = load(&ctx.cwd)?
            .remove(&name)
            .context("unknown MCP procedure")?;
        (saved.source, Some(saved.tools))
    } else {
        let mut source = String::new();
        std::io::stdin()
            .take(SOURCE_LIMIT as u64 + 1)
            .read_to_string(&mut source)?;
        (source, None)
    };
    if let Some(name) = &save {
        ctx.require_project()?;
        ensure!(
            !name.is_empty() && name.len() <= 80,
            "expected a procedure name of 1-80 bytes"
        );
    }
    let data = data
        .map(|s| serde_json::from_str(&s))
        .transpose()?
        .unwrap_or(Value::Null);
    validate(&source)?;
    let mut tools: BTreeMap<_, _> = mcp_stdio::tool_list()
        .into_iter()
        .map(|def| (def["name"].as_str().unwrap().to_owned(), def))
        .collect();
    let clients = RefCell::new(super::mcp_client::connect(servers, actor, &mut tools).await?);
    if let Some(bindings) = &pinned {
        for (id, hash) in bindings {
            ensure!(
                tools.get(id).is_some_and(|t| digest(t) == *hash),
                "tool {id} changed or is unavailable, review the procedure before saving it again"
            );
        }
    }
    let used = Rc::new(RefCell::new(BTreeMap::new()));
    let seen = used.clone();
    let calls = Cell::new(0usize);
    let harness = actor.unwrap_or("cli").to_owned();
    let project = ctx.clone();
    let usage = RefCell::new(mcp_usage::Recorder::new(&ctx.cwd));
    let mut engine = engine();
    engine.register_fn(
        "tool",
        move |name: &str, args: rhai::Map| -> Result<Dynamic, Box<EvalAltResult>> {
            if calls.get() >= 32 {
                return Err("Code Mode call limit exceeded".into());
            }
            calls.set(calls.get() + 1);
            let def = tools.get(name).ok_or("unknown MCP tool")?;
            if pinned.as_ref().is_some_and(|p| !p.contains_key(name)) {
                return Err("tool outside the verified procedure".into());
            }
            let answer = if let Some((server, tool)) = name.split_once('/') {
                let arguments =
                    serde_json::to_value(Dynamic::from_map(args)).map_err(|e| e.to_string())?;
                let mut clients = clients.borrow_mut();
                let client = clients.get_mut(server).ok_or("server unavailable")?;
                let result = tokio::task::block_in_place(|| client.call(tool, def, arguments));
                if let Err(e) = usage
                    .borrow_mut()
                    .record(server, def, &harness, result.is_ok())
                {
                    tracing::warn!("MCP usage unavailable: {e}");
                }
                dynamic(&result.map_err(|e| e.to_string())?).map_err(|e| e.to_string())?
            } else {
                read_tool(&project, &harness, name, def, &mut usage.borrow_mut(), args)
                    .map_err(|e| e.to_string())?
            };
            seen.borrow_mut().insert(name.to_owned(), digest(def));
            Ok(answer)
        },
    );
    let answer = evaluate(engine, &source, &data).map_err(|e| {
        anyhow!(
            "{e}. Calls attempted before this error may have taken effect, check before retrying"
        )
    })?;
    if let Some(name) = save {
        ensure!(
            !used.borrow().is_empty(),
            "no successful tool calls to save"
        );
        let root = local_store::root(&ctx.cwd);
        let _guard = safe_io::ResourceLock::acquire(root.join("local/locks/mcp-procedures.lock"))?;
        let mut saved = load(&ctx.cwd)?;
        ensure!(
            saved.len() < 64 || saved.contains_key(&name),
            "procedure limit reached"
        );
        saved.insert(
            name,
            Procedure {
                source,
                tools: used.take(),
            },
        );
        safe_io::atomic_replace_json(
            &root.join("local/mcp-procedures.json"),
            &serde_json::to_value(&saved)?,
        )?;
    }
    println!("{answer}");
    Ok(())
}
