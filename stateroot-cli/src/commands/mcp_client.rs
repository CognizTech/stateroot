//! Explicit CLI Code Mode sessions. MCP-originating filters cannot launch
//! servers. Bind only the named harness's live, simple global registrations,
//! never a project-supplied command, guessed origin or saved executable.
use anyhow::{anyhow, ensure, Context, Result};
use serde_json::{json, Value};
use stateroot_core::mcp_federation::{self, TransportHint};
use std::{collections::BTreeMap, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdout, Command},
};

pub(super) struct Client {
    child: Child,
    lines: Lines<BufReader<ChildStdout>>,
    next: u32,
    dynamic: bool,
    invalidated: bool,
}

/// Node-based MCP servers on Windows commonly ship a .cmd shim next to
/// the extensionless Unix launcher. CreateProcess only tries .exe by default.
pub(super) fn command(program: &std::ffi::OsStr) -> Command {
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
        let mut cmd = Command::new(resolved);
        cmd.creation_flags(0x08000000);
        cmd
    }
    #[cfg(not(windows))]
    Command::new(program)
}

impl Client {
    async fn send(&mut self, message: Value) -> Result<()> {
        let stdin = self.child.stdin.as_mut().context("MCP server closed")?;
        stdin.write_all(format!("{message}\n").as_bytes()).await?;
        stdin.flush().await?;
        Ok(())
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        ensure!(
            !self.invalidated,
            "MCP catalog invalidated; reconnect before running more tools"
        );
        self.next += 1;
        let id = self.next;
        let mut outgoing = Some(json!({"jsonrpc":"2.0","method":method,"id":id,"params":params}));
        let exchange = async {
            loop {
                // Drain already-readable notifications before committing a send.
                // A notification can also arrive while another server is running.
                let line = tokio::select! {
                    biased;
                    line = self.lines.next_line() => line?.context("MCP server disconnected")?,
                    _ = std::future::ready(()), if outgoing.is_some() => {
                        self.send(outgoing.take().unwrap()).await?;
                        continue;
                    }
                };
                ensure!(line.len() <= 8 * 1024 * 1024, "MCP response exceeds 8 MiB");
                let mut msg: Value = serde_json::from_str(&line)?;
                if let Some(method) = msg["method"].as_str() {
                    if method == "notifications/tools/list_changed" {
                        // Sticky even if a script catches the error. A response
                        // to an interrupted request can still be in the pipe.
                        self.invalidated = true;
                        anyhow::bail!("catalog changed during execution, inspect the server again");
                    }
                    if let Some(request_id) = msg.get("id") {
                        let reply = if method == "ping" {
                            json!({"jsonrpc":"2.0","id":request_id,"result":{}})
                        } else {
                            json!({"jsonrpc":"2.0","id":request_id,"error":{"code":-32601,"message":"Unsupported client request"}})
                        };
                        self.send(reply).await?;
                    }
                    continue;
                }
                ensure!(
                    outgoing.is_none() && msg["id"] == id,
                    "unexpected MCP response ID"
                );
                if let Some(err) = msg.get("error") {
                    anyhow::bail!("MCP request failed: {}", err["message"])
                }
                ensure!(msg["result"].is_object(), "missing MCP result");
                return Ok(msg["result"].take());
            }
        };
        match tokio::time::timeout(Duration::from_secs(60), exchange).await {
            Ok(reply) => reply,
            Err(_) => {
                self.invalidated = true;
                anyhow::bail!("MCP request timed out; check the outcome before retrying")
            }
        }
    }

    async fn definitions(&mut self) -> Result<BTreeMap<String, Value>> {
        let mut params = json!({});
        let mut tools = BTreeMap::new();
        for _ in 0..64 {
            let mut result = self.request("tools/list", params).await?;
            let defs = result["tools"]
                .as_array_mut()
                .context("invalid MCP catalog")?;
            for def in defs.drain(..) {
                let name = def["name"]
                    .as_str()
                    .context("missing MCP tool name")?
                    .to_owned();
                ensure!(
                    !name.contains('/') && tools.insert(name, def).is_none(),
                    "ambiguous tool name"
                );
            }
            let Some(cursor) = result["nextCursor"].as_str() else {
                return Ok(tools);
            };
            params = json!({"cursor":cursor});
        }
        anyhow::bail!("too many catalog pages")
    }

    pub fn call(&mut self, name: &str, expected: &Value, args: Value) -> Result<Value> {
        let result = tokio::runtime::Handle::current().block_on(async {
            // On dynamic servers a read-only exchange orders queued notices
            // ahead of the action, including on Windows overlapped pipes.
            if self.dynamic && self.definitions().await?.get(name) != Some(expected) {
                self.invalidated = true;
                anyhow::bail!("MCP tool {name} changed; call not sent");
            }
            self.request("tools/call", json!({"name":name,"arguments":args}))
                .await
        })?;
        ensure!(
            result["isError"] != true,
            "{name} failed: {}",
            result["content"]
        );
        if let Some(data) = result.get("structuredContent") {
            return Ok(data.clone());
        }
        let parts = result["content"]
            .as_array()
            .context("missing MCP content")?;
        if let [part] = parts.as_slice() {
            if let Some(text) = part["text"].as_str() {
                return Ok(serde_json::from_str(text).unwrap_or_else(|_| json!(text)));
            }
        }
        Ok(result["content"].clone())
    }

    async fn connect(entry: &Value, caller: &str) -> Result<Self> {
        let obj = entry.as_object().context("invalid MCP registration")?;
        ensure!(
            obj.keys().all(|key| matches!(
                key.as_str(),
                "command"
                    | "args"
                    | "env"
                    | "type"
                    | "transport"
                    | "enabled"
                    | "disabled"
                    | "failOnStartupError"
            )) && entry["enabled"] != false
                && entry["disabled"] != true,
            "server has additional client policy or is disabled; use the native tool"
        );
        let mut cmd = command(
            entry["command"]
                .as_str()
                .context("missing MCP command")?
                .as_ref(),
        );
        if let Some(args) = entry.get("args") {
            for arg in args.as_array().context("invalid MCP arguments")? {
                cmd.arg(arg.as_str().context("expected argument string")?);
            }
        }
        if let Some(env) = entry.get("env") {
            for (k, v) in env.as_object().context("invalid MCP environment")? {
                cmd.env(k, v.as_str().context("expected environment string")?);
            }
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut client = Self {
            child,
            lines,
            next: 0,
            dynamic: false,
            invalidated: false,
        };
        let init=client.request("initialize",json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":caller,"version":crate::cli::BUILD_VERSION}})).await?;
        client.dynamic = init
            .pointer("/capabilities/tools/listChanged")
            .and_then(Value::as_bool)
            == Some(true);
        client
            .send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .await?;
        Ok(client)
    }
}

pub(super) async fn connect(
    names: &[String],
    caller: Option<&str>,
    defs: &mut BTreeMap<String, Value>,
) -> Result<BTreeMap<String, Client>> {
    let mut clients = BTreeMap::new();
    if names.is_empty() {
        return Ok(clients);
    }
    let harness =
        caller.context("use --actor to select the exact harness configuration for --server")?;
    let found = mcp_federation::discover_all(None, None).map_err(|e| anyhow!(e))?;
    for name in names {
        ensure!(
            !name.contains('/') && !clients.contains_key(name),
            "invalid or duplicate server"
        );
        let mut matches = found
            .iter()
            .filter(|s| s.origin_harness == harness && s.name == *name);
        let server = matches
            .next()
            .with_context(|| format!("no global {name} on {harness}"))?;
        ensure!(
            server.transport_hint == TransportHint::Stdio
                && matches.all(|s| s.entry_digest == server.entry_digest),
            "ambiguous or non-stdio registration, use the native tool"
        );
        let mut client = Client::connect(&server.entry, harness).await?;
        for (tool, def) in client.definitions().await? {
            defs.insert(format!("{name}/{tool}"), def);
        }
        clients.insert(name.clone(), client);
    }
    Ok(clients)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn queued_catalog_change_stops_calls_even_if_the_program_catches_the_error() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("unexpected-call");
        let script = r#"
while IFS= read -r request; do
    case "$request" in
        *'"method":"initialize"'*) echo '{"id":1,"result":{"capabilities":{"tools":{"listChanged":true}}}}' ;;
        *'"method":"tools/list"'*)
            echo '{"id":2,"result":{"tools":[{"name":"read"}]}}'
            echo '{"method":"notifications/tools/list_changed"}' ;;
        *'"method":"tools/call"'*) echo called > "$1"; exit 1 ;;
    esac
done"#;
        let entry = json!({"command":"/bin/sh","args":["-c",script,"mock",marker]});
        let mut client = Client::connect(&entry, "test").await.unwrap();
        let defs = client.definitions().await.unwrap();
        tokio::task::spawn_blocking(move || {
            for _ in 0..2 {
                assert!(client.call("read", &defs["read"], json!({})).is_err());
                assert!(client.invalidated);
            }
        })
        .await
        .unwrap();
        assert!(!marker.exists());
    }
}
