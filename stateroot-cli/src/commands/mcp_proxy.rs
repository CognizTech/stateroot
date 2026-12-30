//! One long-lived child per configured stdio server. Keep both JSON-RPC
//! directions open, including notifications, cancellation and server requests.
//!
//! Ordinary project `tools/call` traffic stays transparent. An explicitly
//! identified logical operation (`stateroot/operation-key`) records a stable
//! key and input identity before submission and recovers uncertain sends from
//! supported provider evidence. Direct Code Mode transport calls are outside
//! this guarantee.
use super::{
    mcp_catalog::{Call, Catalog},
    mcp_operation::{self, LookupPending, OperationPending, OperationPlan, OperationTarget},
    Ctx,
};
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use stateroot_core::{local_store, safe_io::ResourceLock};
use std::{collections::HashMap, ffi::OsString, io::BufRead, process::Stdio};
use tokio::io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};

enum Pending {
    List {
        stale: bool,
    },
    Initialize,
    Forward,
    Tool {
        call: Option<Call>,
        operation: Option<OperationPending>,
    },
    Lookup {
        lookup: LookupPending,
        call: Option<Call>,
    },
}

async fn send(out: &mut (impl AsyncWrite + Unpin), msg: &Value) -> Result<()> {
    let mut bytes = serde_json::to_vec(msg)?;
    bytes.push(b'\n');
    out.write_all(&bytes).await?;
    out.flush().await?;
    Ok(())
}

fn next_lookup_id(pending: &HashMap<Value, Pending>) -> Value {
    loop {
        let id = Value::String(format!(
            "stateroot-operation-lookup-{}",
            uuid::Uuid::new_v4().simple()
        ));
        if !pending.contains_key(&id) {
            return id;
        }
    }
}

fn next_lookup_deadline(pending: &HashMap<Value, Pending>) -> Option<tokio::time::Instant> {
    pending
        .values()
        .filter_map(|pending| match pending {
            Pending::Lookup { lookup, .. } => Some(lookup.deadline),
            _ => None,
        })
        .min()
}

fn instrumented_pending(pending: &HashMap<Value, Pending>) -> bool {
    pending.values().any(|pending| {
        matches!(
            pending,
            Pending::Tool {
                operation: Some(_),
                ..
            } | Pending::Lookup { .. }
        )
    })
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
    let mut pending: HashMap<Value, Pending> = HashMap::new();
    let mut catalog = Catalog::new(&ctx.cwd);
    let mut caller = String::from("unknown");
    let mut provider_lookup: Option<String> = None;
    let mut open = true;
    loop {
        tokio::select! {
            biased;
            response = replies.next_line() => {
                let Some(line)=response? else {break};
                if line.trim().is_empty() {continue}
                let mut msg:Value=serde_json::from_str(&line)?;
                if msg["method"]=="notifications/tools/list_changed" {
                    catalog.clear();
                    for pending in pending.values_mut() {
                        if let Pending::List { stale } = pending {
                            *stale = true;
                        }
                    }
                } else if msg.get("method").is_some() {
                    send(&mut out,&msg).await?;
                    continue;
                } else {
                    match pending.remove(&msg["id"]) {
                        Some(Pending::List { stale }) => {
                            if !stale {
                                catalog.clear();
                                if msg.pointer("/result/nextCursor").is_some() {
                                    catalog.passthrough();
                                } else if let Some(tools)=msg.pointer_mut("/result/tools").and_then(Value::as_array_mut) {
                                    catalog.project(tools);
                                }
                            }
                        }
                        Some(Pending::Initialize) => {
                            provider_lookup = mcp_operation::provider_lookup_from_initialize(&msg);
                        }
                        Some(Pending::Forward) => {}
                        Some(Pending::Tool { call, operation }) => {
                            if let Some(operation) = operation {
                                match mcp_operation::finish_tool_reply(&ctx.cwd, operation, &msg) {
                                    Ok(mut reply) => {
                                        if let Some(call) = call {
                                            call.finish(&mut catalog.usage, server, &caller, &mut reply);
                                        }
                                        send(&mut out, &reply).await?;
                                    }
                                    Err(reply) => send(&mut out, &reply).await?,
                                }
                                continue;
                            }
                            if let Some(call) = call {
                                call.finish(&mut catalog.usage, server, &caller, &mut msg);
                            }
                        }
                        Some(Pending::Lookup { lookup, call }) => {
                            let client_id = lookup.client_id.clone();
                            let client_request = lookup.client_request.clone();
                            let intent_sha256 = lookup.intent_sha256.clone();
                            let key = lookup.key.clone();
                            match mcp_operation::apply_lookup(&ctx.cwd, lookup, &msg) {
                                mcp_operation::LookupApply::Reply(mut reply) => {
                                    reply["id"] = client_id;
                                    if let Some(call) = call {
                                        call.finish(&mut catalog.usage, server, &caller, &mut reply);
                                    }
                                    send(&mut out, &reply).await?;
                                }
                                mcp_operation::LookupApply::Retry { mut record, attempt_id, lock } => {
                                    if let Err(reason) = mcp_operation::begin_send(&ctx.cwd, &key, &mut record, &attempt_id) {
                                        let _ = mcp_operation::mark_attempt_unresolved(&ctx.cwd, &key, &mut record, &attempt_id, "send_prepare_failed");
                                        let reply = mcp_operation::operation_error(
                                            &client_id, &key, "unresolved",
                                            &format!("MCP operation {key} could not prepare a retry after proven unsent lookup ({reason}); no new attempt was sent."),
                                        );
                                        send(&mut out, &reply).await?;
                                        continue;
                                    }
                                    match mcp_operation::build_outgoing_request(&client_request, &key, &intent_sha256, &attempt_id, true) {
                                        Err(_) => {
                                            let _ = mcp_operation::mark_attempt_unresolved(&ctx.cwd, &key, &mut record, &attempt_id, "send_request_invalid");
                                            let reply = mcp_operation::operation_error(
                                                &client_id, &key, "unresolved",
                                                &format!("MCP operation {key} retry request could not be formed; no new attempt was sent."),
                                            );
                                            send(&mut out, &reply).await?;
                                        }
                                        Ok(outgoing) => {
                                            if send(input.as_mut().unwrap(), &outgoing).await.is_err() {
                                                let _ = mcp_operation::mark_attempt_unresolved(&ctx.cwd, &key, &mut record, &attempt_id, "provider_send_failed");
                                                let reply = mcp_operation::operation_error(
                                                    &client_id, &key, "unresolved",
                                                    &format!("MCP operation {key} provider send failed after proven unsent lookup; outcome uncertain and no new attempt was sent."),
                                                );
                                                send(&mut out, &reply).await?;
                                            } else if mcp_operation::finish_sent(&ctx.cwd, &key, &mut record, &attempt_id).is_err() {
                                                let reply = mcp_operation::operation_error(
                                                    &client_id, &key, "unresolved",
                                                    &format!("MCP operation {key} was sent but evidence state could not be updated; check provider evidence before retrying."),
                                                );
                                                send(&mut out, &reply).await?;
                                            } else {
                                                pending.insert(client_id, Pending::Tool {
                                                    call,
                                                    operation: Some(OperationPending { key, intent_sha256, attempt_id, lock }),
                                                });
                                            }
                                        }
                                    }
                                }
                            }
                            continue;
                        }
                        None => {
                            if instrumented_pending(&pending) {
                                continue;
                            }
                        }
                    }
                    send(&mut out,&msg).await?;
                }
            }
            _ = catalog.usage.due() => catalog.usage.flush_quietly(),
            _ = async {
                match next_lookup_deadline(&pending) {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                let now = tokio::time::Instant::now();
                let expired: Vec<Value> = pending.iter().filter_map(|(id, pending)| match pending {
                    Pending::Lookup { lookup, .. } if lookup.deadline <= now => Some(id.clone()),
                    _ => None,
                }).collect();
                for id in expired {
                    if let Some(Pending::Lookup { lookup, .. }) = pending.remove(&id) {
                        let LookupPending { key, actor, client_id, mut record, lock: _lock, .. } = lookup;
                        let reply = mcp_operation::record_lookup_unresolved(
                            &ctx.cwd, &key, &mut record, &actor, &client_id, "provider_lookup_timed_out",
                        );
                        send(&mut out, &reply).await?;
                    }
                }
            }
            request = incoming.recv(), if open => {
                let Some(line)=request else {
                    drop(input.take());
                    open=false;
                    continue;
                };
                let line=line?;
                if line.trim().is_empty() {continue}
                let mut req:Value=serde_json::from_str(&line)?;
                if req.get("method").is_none() {
                    send(input.as_mut().unwrap(),&req).await?;
                    continue;
                }
                let id=req.get("id").cloned();
                let method=req["method"].as_str();
                if method==Some("notifications/cancelled") {
                    if let Some(request_id)=req.pointer("/params/requestId").cloned() {
                        if let Some(Pending::Tool { operation: Some(operation), .. }) = pending.remove(&request_id) {
                            if let Ok(Some(mut record))=mcp_operation::read_record(&ctx.cwd,&operation.key) {
                                let _=mcp_operation::mark_attempt_unresolved(&ctx.cwd,&operation.key,&mut record,&operation.attempt_id,"client_cancelled");
                            }
                        }
                        let lookup_ids: Vec<Value> = pending.iter().filter_map(|(lookup_id, pending)| match pending {
                            Pending::Lookup { lookup, .. } if lookup.client_id == request_id => Some(lookup_id.clone()),
                            _ => None,
                        }).collect();
                        for lookup_id in lookup_ids {
                            pending.remove(&lookup_id);
                        }
                    }
                }
                match method {
                    Some("initialize") => {
                        if let Some(client)=req.pointer("/params/clientInfo/name").and_then(Value::as_str) {
                            caller=stateroot_core::skill_federation::normalize_harness(client);
                        }
                        if let Some(id)=id { pending.insert(id, Pending::Initialize); }
                    }
                    Some("tools/list") if req.pointer("/params/cursor").is_none() => {
                        if let Some(id)=id { pending.insert(id, Pending::List { stale: false }); }
                    }
                    Some("tools/call") => {
                        let call = match catalog.begin(&ctx.cwd,server,&mut req) {
                            Ok(call) => call,
                            Err(reply) => { send(&mut out,&reply).await?; continue; }
                        };
                        if let Some(client_id) = id.clone() {
                            if local_store::is_stateroot_dir(&ctx.cwd) {
                                match mcp_operation::instrumented_request(&req) {
                                    Err(reason) => {
                                        let reply = mcp_operation::operation_error(&client_id, "", "rejected_invalid_request", &reason);
                                        send(&mut out, &reply).await?;
                                        continue;
                                    }
                                    Ok(Some((hint, name, arguments))) => {
                                        let intent_sha256 = mcp_operation::intent_digest(server, &name, &arguments);
                                        let key = mcp_operation::resolve_key(&hint);
                                        let lock = match ResourceLock::acquire_with_budget(mcp_operation::operation_lock_path(&ctx.cwd, &key), 1, 0) {
                                            Ok(lock) => lock,
                                            Err(error) => {
                                                let reply = mcp_operation::operation_error(
                                                    &client_id, &key, "in_progress",
                                                    &format!("MCP operation {key} is already in progress or its ownership is unverifiable ({error}); no new attempt was sent. Check the outcome before retrying."),
                                                );
                                                send(&mut out, &reply).await?;
                                                continue;
                                            }
                                        };
                                        let existing = match mcp_operation::read_record(&ctx.cwd, &key) {
                                            Ok(record) => record,
                                            Err(reason) => {
                                                let reply = mcp_operation::operation_error(
                                                    &client_id, &key, "unresolved",
                                                    &format!("MCP operation {key} evidence could not be read ({reason}); no new attempt was sent."),
                                                );
                                                send(&mut out, &reply).await?;
                                                continue;
                                            }
                                        };
                                        let target = OperationTarget { project: &ctx.cwd, server, tool: &name, actor: &caller };
                                        let plan = match mcp_operation::plan_operation(target, existing, &key, &intent_sha256, &client_id, provider_lookup.is_some()) {
                                            Ok(plan) => plan,
                                            Err(reason) => {
                                                let reply = mcp_operation::operation_error(
                                                    &client_id, &key, "unresolved",
                                                    &format!("MCP operation {key} could not be planned ({reason}); no new attempt was sent."),
                                                );
                                                send(&mut out, &reply).await?;
                                                continue;
                                            }
                                        };
                                        match plan {
                                            OperationPlan::Refuse { status, reason } => {
                                                send(&mut out, &mcp_operation::operation_error(&client_id, &key, status, &reason)).await?;
                                            }
                                            OperationPlan::Replay { mut reply } => {
                                                if let Some(call) = call {
                                                    call.finish(&mut catalog.usage, server, &caller, &mut reply);
                                                }
                                                send(&mut out, &reply).await?;
                                            }
                                            OperationPlan::Lookup { record, attempt_id, allow_retry_on_unsent } => {
                                                let lookup_id = next_lookup_id(&pending);
                                                let lookup_method = provider_lookup.clone().unwrap_or_else(|| mcp_operation::LOOKUP_METHOD.to_string());
                                                let lookup_request = json!({
                                                    "jsonrpc": "2.0",
                                                    "id": lookup_id,
                                                    "method": lookup_method,
                                                    "params": { "key": key, "intent_sha256": intent_sha256, "attempt": attempt_id }
                                                });
                                                if send(input.as_mut().unwrap(), &lookup_request).await.is_err() {
                                                    let lookup = LookupPending {
                                                        key, intent_sha256, attempt_id, actor: caller.clone(), client_id, client_request: req, record,
                                                        allow_retry_on_unsent, deadline: tokio::time::Instant::now(), lock,
                                                    };
                                                    let LookupPending { key, actor, client_id, mut record, .. } = lookup;
                                                    let reply = mcp_operation::record_lookup_unresolved(&ctx.cwd, &key, &mut record, &actor, &client_id, "provider_lookup_send_failed");
                                                    send(&mut out, &reply).await?;
                                                } else {
                                                    pending.insert(lookup_id, Pending::Lookup {
                                                        lookup: LookupPending {
                                                            key, intent_sha256, attempt_id, actor: caller.clone(), client_id, client_request: req, record,
                                                            allow_retry_on_unsent,
                                                            deadline: tokio::time::Instant::now() + mcp_operation::lookup_timeout(),
                                                            lock,
                                                        },
                                                        call,
                                                    });
                                                }
                                            }
                                            OperationPlan::Send { mut record, attempt_id } => {
                                                if let Err(reason) = mcp_operation::begin_send(&ctx.cwd, &key, &mut record, &attempt_id) {
                                                    let _ = mcp_operation::mark_attempt_unresolved(&ctx.cwd, &key, &mut record, &attempt_id, "send_prepare_failed");
                                                    send(&mut out, &mcp_operation::operation_error(&client_id, &key, "unresolved", &format!("MCP operation {key} could not prepare submission ({reason}); no new attempt was sent."))).await?;
                                                    continue;
                                                }
                                                let outgoing = match mcp_operation::build_outgoing_request(&req, &key, &intent_sha256, &attempt_id, provider_lookup.is_some()) {
                                                    Ok(outgoing) => outgoing,
                                                    Err(_) => {
                                                        let _ = mcp_operation::mark_attempt_unresolved(&ctx.cwd, &key, &mut record, &attempt_id, "send_request_invalid");
                                                        send(&mut out, &mcp_operation::operation_error(&client_id, &key, "unresolved", &format!("MCP operation {key} request could not be formed; no new attempt was sent."))).await?;
                                                        continue;
                                                    }
                                                };
                                                if send(input.as_mut().unwrap(), &outgoing).await.is_err() {
                                                    let _ = mcp_operation::mark_attempt_unresolved(&ctx.cwd, &key, &mut record, &attempt_id, "provider_send_failed");
                                                    send(&mut out, &mcp_operation::operation_error(&client_id, &key, "unresolved", &format!("MCP operation {key} provider send failed; outcome uncertain and no new attempt was sent."))).await?;
                                                    continue;
                                                }
                                                if mcp_operation::finish_sent(&ctx.cwd, &key, &mut record, &attempt_id).is_err() {
                                                    send(&mut out, &mcp_operation::operation_error(&client_id, &key, "unresolved", &format!("MCP operation {key} was sent but evidence state could not be updated; check provider evidence before retrying."))).await?;
                                                    continue;
                                                }
                                                pending.insert(client_id, Pending::Tool {
                                                    call,
                                                    operation: Some(OperationPending { key, intent_sha256, attempt_id, lock }),
                                                });
                                            }
                                        }
                                        continue;
                                    }
                                    Ok(None) => {}
                                }
                            }
                            pending.insert(client_id, Pending::Tool { call, operation: None });
                        }
                    }
                    _ => {
                        if let Some(id)=id { pending.insert(id, Pending::Forward); }
                    }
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
