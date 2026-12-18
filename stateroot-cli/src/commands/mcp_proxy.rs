//! One long-lived child per configured stdio server. Keep both JSON-RPC
//! directions open, including notifications, cancellation and server requests.
use super::{
    mcp_catalog::{Call, Catalog},
    Ctx,
};
use anyhow::{ensure, Result};
use serde_json::Value;
use std::{collections::HashMap, ffi::OsString, io::BufRead, process::Stdio};
use tokio::io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};

enum Pending {
    List,
    Tool(Call),
}

async fn send(out: &mut (impl AsyncWrite + Unpin), msg: &Value) -> Result<()> {
    let mut bytes = serde_json::to_vec(msg)?;
    bytes.push(b'\n');
    out.write_all(&bytes).await?;
    out.flush().await?;
    Ok(())
}

pub async fn run(ctx: &Ctx, server: &str, command: &[OsString]) -> Result<()> {
    ensure!(!command.is_empty(), "missing MCP executable");
    let mut child = super::mcp_client::command(&command[0])
        .args(&command[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut input = child.stdin.take();
    let mut replies = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut out = tokio::io::stdout();
    // A blocked Tokio stdin read would keep the runtime alive on child exit.
    let (tx, mut incoming) = tokio::sync::mpsc::channel(16);
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            if tx.blocking_send(line).is_err() {
                break;
            }
        }
    });
    let mut pending = HashMap::new();
    let mut catalog = Catalog::new(&ctx.cwd);
    let mut caller = String::from("unknown");
    let mut open = true;
    loop {
        tokio::select! {
            // Handle an already-buffered invalidation before a cached call.
            biased;
            response = replies.next_line() => {
                let Some(line)=response? else {break};
                if line.trim().is_empty() {continue}
                let mut msg:Value=serde_json::from_str(&line)?;
                if msg["method"]=="notifications/tools/list_changed" {
                    catalog.clear();
                    // In-flight lists predate the invalidation. Their replies
                    // cannot re-establish adapter ownership.
                    pending.retain(|_,op| !matches!(op, Pending::List));
                } else if msg.get("method").is_none() {
                    match pending.remove(&msg["id"]) {
                        Some(Pending::List) => {
                            // Do not introduce a synthetic name before we
                            // know whether a later page already defines it.
                            catalog.clear();
                            if msg.pointer("/result/nextCursor").is_some() {
                                catalog.passthrough();
                            } else {
                                if let Some(tools)=msg.pointer_mut("/result/tools").and_then(Value::as_array_mut) {
                                    catalog.project(tools);
                                }
                            }
                        }
                        Some(Pending::Tool(call))=>call.finish(&mut catalog.usage,server,&caller,&mut msg),
                        None=>{}
                    }
                }
                send(&mut out,&msg).await?;
            }
            _ = catalog.usage.due() => catalog.usage.flush_quietly(),
            request = incoming.recv(), if open => {
                let Some(line)=request else {
                    drop(input.take());
                    open=false;
                    continue;
                };
                let line=line?;
                if line.trim().is_empty() {continue}
                let mut req:Value=serde_json::from_str(&line)?;
                let id=req.get("id").cloned();
                match req["method"].as_str() {
                    Some("initialize") => {
                        if let Some(client)=req.pointer("/params/clientInfo/name").and_then(Value::as_str) {
                            caller=stateroot_core::skill_federation::normalize_harness(client);
                        }
                    }
                    Some("tools/list") if req.pointer("/params/cursor").is_none() => {
                        if let Some(id)=id {pending.insert(id,Pending::List);}
                    }
                    Some("tools/call") => match catalog.begin(&ctx.cwd,server,&mut req) {
                        Ok(Some(call)) => {pending.insert(req["id"].clone(),Pending::Tool(call));}
                        Ok(None)=>{}
                        Err(reply)=>{send(&mut out,&reply).await?; continue}
                    }
                    _ => {}
                }
                send(input.as_mut().unwrap(),&req).await?;
            }
            _ = tokio::time::sleep(std::time::Duration::from_secs(5)), if !open => {
                anyhow::bail!("MCP server did not exit after stdin closed");
            }
        }
    }
    let exit = tokio::time::timeout(std::time::Duration::from_secs(5), child.wait()).await??;
    ensure!(exit.success(), "MCP server {server} exited with {exit}");
    Ok(())
}
