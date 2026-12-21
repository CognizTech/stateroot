use super::{active_harness, Ctx};
use crate::cli::{PeerAction, PeerArgs};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use stateroot_core::peers::{DeliveryMode, Kind, Mailbox, Message, Peer};
use std::io::{BufRead, Write};
use std::path::Path;

pub(super) mod create;
pub(super) mod reopen;

const WAKE_NOT_CONFIRMED: &str = "Queued for the receiving session. No native wake was confirmed.";

fn hook_delivery_detail(harness: &str) -> Option<&'static str> {
    match harness {
        "chatgpt-work"|"claude-cowork"|"kimi-work"|"workbuddy"=>Some(
            "Queued for this desktop conversation. No idle wake confirmed. The next native hook or session-bound resume can present it.",
        ),
        "cursor" => Some(
            "Queued for the addressed Cursor Desktop chat. It can receive at a completed turn or on its next prompt.",
        ),
        "claude" => Some(
            "Queued for the addressed Claude Code chat. Check the native delivery receipt or the receiving session's next hook.",
        ),
        _ => None,
    }
}

/// Digest scheduling can fall back to a message ID or a minted cwd-based
/// identity. Those values cannot distinguish independently open conversations.
pub(super) fn observed(
    project: &Path,
    harness: &str,
    payload: &Value,
) -> Result<Option<(Mailbox, Peer)>> {
    let Some(id) = observed_session(harness, payload) else {
        return Ok(None);
    };
    let mail = Mailbox::open(project)?;
    let peer = create::register(&mail, project, harness, id)?;
    if matches!(
        payload["hook_event_name"].as_str(),
        Some("SessionStart" | "UserPromptSubmit")
    ) {
        if let Err(error) = reopen::observe(&mail, &peer, project, payload) {
            tracing::debug!("native peer ownership unavailable: {error:#}");
        }
    }
    Ok(Some((mail, peer)))
}

pub(super) fn observed_session<'a>(harness: &str, payload: &'a Value) -> Option<&'a str> {
    // Native child callbacks can carry their parent's session ID.
    if payload["parent_session_id"]
        .as_str()
        .is_some_and(|id| !id.is_empty())
        || (matches!(
            harness,
            "claude-code" | "codex" | "chatgpt-work" | "claude-cowork" | "workbuddy" | "kimi-work"
        ) && payload["agent_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty()))
    {
        return None;
    }
    let id = match harness {
        "openclaw" | "opencode" => payload["native_session_id"].as_str(),
        _ => [
            "session_id",
            "sessionId",
            "conversation_id",
            "conversationId",
            "composerId",
        ]
        .into_iter()
        .find_map(|key| payload[key].as_str().filter(|id| !id.trim().is_empty()))
        .or_else(|| payload.pointer("/session/id").and_then(Value::as_str)),
    };
    id.map(str::trim)
        .filter(|id| !id.is_empty() && *id != "unknown" && !id.starts_with("anon-"))
}

fn location(peer: &Peer) -> String {
    match &peer.fork {
        Some(fork) => format!("{} on fork {fork}", peer.harness),
        None => format!("{} on trunk", peer.harness),
    }
}

fn message_source(message: &Message) -> String {
    match &message.from_project {
        Some(project) => format!(
            "{} in project {:?} (ID {}, peer {})",
            location(&project.sender),
            project.name,
            project.id,
            project.sender.address
        ),
        None => location(&message.from),
    }
}

pub(super) fn native_input(msg: &Message) -> String {
    format!(
        "StateRoot peer delivery {} for {}\n{}",
        msg.thread,
        msg.to,
        notice(msg)
    )
}

/// A native submit can itself be the model-visible user message. Correlate
/// it to the retained exchange before issuing a presentation receipt.
pub(super) fn received_native_input(mail: &Mailbox, peer: &Peer, payload: &Value) -> Result<bool> {
    let prompt = &payload["prompt"];
    let text = prompt
        .as_str()
        .or_else(|| match prompt.as_array()?.as_slice() {
            [part] if peer.harness == "kimi" && part["type"] == "text" => part["text"].as_str(),
            _ => None,
        });
    let Some(prompt) = text else {
        return Ok(false);
    };
    let Some(header) = prompt
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("StateRoot peer delivery "))
    else {
        return Ok(false);
    };
    let Some((thread, to)) = header.split_once(" for ") else {
        return Ok(false);
    };
    if to != peer.address {
        return Ok(false);
    }
    let exchange = mail.thread(thread)?;
    let leg = if exchange.question.message.to == to {
        exchange.question
    } else if let Some(reply) = exchange.reply.filter(|r| r.message.to == to) {
        reply
    } else {
        return Ok(false);
    };
    if native_input(&leg.message) != prompt {
        return Ok(false);
    }
    if !leg.presented {
        mail.acknowledge(peer, thread)?;
    }
    Ok(true)
}

/// The stored text remains available verbatim through peer show.
pub(super) fn notice(message: &Message) -> String {
    let kind = match message.kind {
        Kind::Question if message.one_way => "notice",
        Kind::Question => "question",
        Kind::Reply => "reply",
    };
    let mut end = message.text.len().min(1200);
    while !message.text.is_char_boundary(end) {
        end -= 1;
    }
    let body = message.text[..end]
        .lines()
        .map(|line| format!("> {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    let source = message
        .root
        .as_deref()
        .map(|root| format!(" at root {root}"))
        .unwrap_or_default();
    let plan = message
        .plan
        .as_deref()
        .map(|id| format!(", plan {id}"))
        .unwrap_or_default();
    let mut text = if message.from.harness == "stateroot"
        && message.from.session.starts_with("schedule/")
        && message.one_way
    {
        format!("StateRoot scheduled task\n{body}")
    } else if message.is_delegation_notice() {
        format!("StateRoot delegation notice\n{body}")
    } else {
        format!(
            "StateRoot peer {kind} from {}{source}{plan}\n{body}",
            message_source(message)
        )
    };
    if end < message.text.len() {
        text.push_str(&format!(
            "\nFull text: stateroot peer show {}",
            message.thread
        ));
    }
    if message.kind == Kind::Question && !message.one_way {
        text.push_str(&format!(
            "\nstateroot peer reply {} '<answer>' --as {}",
            message.thread, message.to
        ));
    } else {
        text.push_str(&format!(
            "\nExchange {}. No answer requested.",
            message.thread
        ));
    }
    text
}

pub(super) async fn wake(mail: &Mailbox, msg: &Message) -> Result<Option<&'static str>> {
    let recipient = mail.resolve_recipient(&msg.to)?;
    if recipient.harness == "claude" {
        return Ok(
            super::peer_claude::signal(mail, msg)?.or_else(|| hook_delivery_detail("claude"))
        );
    }
    if !matches!(recipient.harness.as_str(), "codex" | "kimi") {
        return Ok(hook_delivery_detail(&recipient.harness));
    }
    let Some(_guard) = mail.try_dispatch(msg)? else {
        return Ok(Some(
            "A receiver is processing this message. Check its presentation receipt.",
        ));
    };
    #[cfg(unix)]
    if let Some(receipt) = super::peer_codex::wake(mail, msg).await? {
        return Ok(Some(receipt));
    }
    super::peer_kimi_web::wake(mail, msg).await
}

async fn wake_receipt(mail: &Mailbox, msg: &Message, allow_reopen: bool) -> String {
    let native = wake(mail, msg).await.map(|v| v.map(str::to_owned));
    let result = if allow_reopen {
        // Preserve any native receipt. Only a still-queued message and
        // verified closed receiver may start a new terminal.
        match reopen::try_start(mail, msg) {
            Ok(Some(detail)) => Ok(Some(detail)),
            Ok(None) => native,
            Err(error) => Err(error),
        }
    } else {
        native
    };
    let report = match result {
        Ok(Some(receipt)) => format!("\n{receipt}"),
        Ok(None) => format!("\n{WAKE_NOT_CONFIRMED}"),
        Err(error) => format!("\nPeer message retained in its inbox. Wake unavailable: {error:#}"),
    };
    if let Ok(leg) = mail.delivery(msg) {
        if matches!(leg.state, "queued" | "uncertain") {
            if let Err(err) = mail.record_wake_detail(msg, report.trim()) {
                tracing::warn!("peer wake diagnostic could not be recorded: {err}");
            }
        }
    }
    report
}

/// Sender-side crashes can leave mail on disk before the host is contacted.
/// Plugin receivers observe their own directories. Recover server submissions
/// from the existing continuity sweep, respecting native admission evidence.
pub(super) fn schedule_recovery(project: &Path) -> Result<()> {
    let peers = stateroot_core::local_store::root(project).join("local/peers-v1");
    if !peers.try_exists()? {
        return Ok(());
    }
    let Some(guard) =
        stateroot_core::safe_io::ResourceMutationGuard::acquire(peers.join("recovery"))?
    else {
        return Ok(());
    };
    let project = project.to_owned();
    tokio::spawn(async move {
        let _guard = guard;
        if let Err(err) = recover(&project).await {
            tracing::debug!("peer delivery reconciliation unavailable: {err:#}");
        }
    });
    Ok(())
}

async fn recover(project: &Path) -> Result<()> {
    let mail = Mailbox::open(project)?;
    for entry in mail.registrations()? {
        let Ok(peer) =
            entry.inspect_err(|err| tracing::debug!("peer registration unavailable: {err}"))
        else {
            continue;
        };
        let live_transport = matches!(peer.harness.as_str(), "codex" | "kimi" | "claude");
        let retained_route = reopen::has_route(&mail, &peer);
        if !live_transport && !retained_route {
            continue;
        }
        let Ok(messages) = mail.inbox(&peer, usize::MAX).inspect_err(|err| {
            tracing::debug!("peer inbox {} unavailable: {err}", peer.address);
        }) else {
            continue;
        };
        // An older passive message must not starve new retained launch
        // intent if the sender exited before attempting cold delivery.
        if retained_route && messages.first().is_some_and(|m| !m.reopen_on_delivery) {
            if let Some(pending) = messages.iter().find(|m| m.reopen_on_delivery) {
                if let Ok(Some(detail)) = reopen::try_start(&mail, pending) {
                    mail.record_wake_detail(pending, &detail)?;
                    continue;
                }
            }
        }
        for pending in messages {
            let Ok(delivery) = mail.delivery(&pending) else {
                continue;
            };
            if delivery.state == "queued"
                || (matches!(peer.harness.as_str(), "kimi" | "claude")
                    && delivery.state == "uncertain")
            {
                // One outstanding admission attempt per recipient per sweep.
                // Offline routes retain their mail for the next sweep.
                let cold =
                    pending.reopen_on_delivery && retained_route && delivery.state == "queued";
                if !live_transport && !cold {
                    continue;
                }
                wake_receipt(&mail, &pending, cold).await;
                // Claude only reads back an already-issued notification in
                // this state. An older unconfirmed receipt must not starve
                // the next queued message for this conversation.
                if peer.harness != "claude" || delivery.state != "uncertain" {
                    break;
                }
            }
        }
    }
    Ok(())
}

pub async fn run(ctx: &Ctx, args: PeerArgs, actor: Option<&str>) -> Result<()> {
    if let PeerAction::CodexLauncher { codex } = &args.action {
        #[cfg(unix)]
        return super::peer_codex::launcher(&ctx.config_dir, codex);
        #[cfg(not(unix))]
        {
            let _ = codex;
            anyhow::bail!("The Codex peer launcher requires a Unix host");
        }
    }
    let mail = Mailbox::open(&ctx.cwd)?;
    let own = || {
        mail.own(
            args.address.as_deref().context(
                "supply your session address with --as (shown by its hook or peer join)",
            )?,
            actor,
        )
        .map_err(anyhow::Error::from)
    };
    let print = |data: Value, text: String| -> Result<()> {
        if args.json {
            println!("{}", serde_json::to_string(&data)?);
        } else if !text.is_empty() {
            println!("{text}");
        }
        Ok(())
    };
    match args.action {
        PeerAction::Receive { mode, thread } => {
            let peer = own()?;
            let offer = match thread.as_deref() {
                Some(id) => mail.offer_thread(&peer, mode, id)?,
                None => mail.offer(&peer, mode)?,
            };
            let Some((_presentation, message)) = offer else {
                return Ok(());
            };
            let prior = mail.delivery(&message)?;
            let offered = json!({"thread":message.thread,"to":message.to,"notice":notice(&message),"mode":message.mode,"one_way":message.one_way,"uncertain":prior.state=="uncertain","accepted":prior.native.is_some()});
            let mut stdout = std::io::stdout().lock();
            writeln!(stdout, "{offered}")?;
            stdout.flush()?;
            let mut confirmed = String::new();
            let mut input = std::io::stdin().lock();
            while input.read_line(&mut confirmed)? > 0 {
                let line = confirmed.trim_end();
                if line.starts_with('{') {
                    #[derive(serde::Deserialize)]
                    struct Presentation {
                        thread: String,
                        mode: DeliveryMode,
                        native_id: Option<String>,
                        stage: Option<String>,
                    }
                    let ack: Presentation = serde_json::from_str(line)?;
                    ensure!(
                        ack.thread == message.thread,
                        "peer receipt does not match the offered message"
                    );
                    ensure!(
                        ack.mode == message.mode || ack.mode == DeliveryMode::Followup,
                        "unexpected escalation of peer delivery"
                    );
                    if let Some(stage) = ack.stage {
                        ensure!(stage == "attempting", "unrecognized native receipt stage");
                        mail.record_receiver_attempt(&message)?;
                        writeln!(
                            stdout,
                            "{}",
                            json!({"thread":message.thread,"stage":"attempting"})
                        )?;
                        stdout.flush()?;
                        confirmed.clear();
                        continue;
                    }
                    mail.record_native(
                        &message,
                        &peer.harness,
                        ack.mode,
                        ack.native_id.as_deref(),
                    )?;
                } else {
                    ensure!(
                        line == message.thread,
                        "peer receipt does not match the offered message"
                    );
                }
                mail.acknowledge(&peer, &message.thread)?;
                break;
            }
            Ok(())
        }
        PeerAction::HostConversation { request_id } => create::host(ctx, &mail, request_id),
        PeerAction::Create(params) => {
            let (data, text) = create::start(ctx, &mail, own()?, params).await?;
            let failed = matches!(data["state"].as_str(), Some("failed" | "interrupted"));
            print(data, text)?;
            ensure!(
                !failed,
                "independent peer launch did not finish successfully"
            );
            Ok(())
        }
        PeerAction::Status { request_id } => {
            let (data, text) = create::status(&mail, request_id)?;
            print(data, text)
        }
        PeerAction::List => {
            let peers = mail.peers()?;
            let rows = peers
                .iter()
                .map(|p| format!("{}  {}  session {}", p.address, location(p), p.session))
                .collect::<Vec<_>>();
            print(
                json!(peers),
                if rows.is_empty() {
                    "No sessions registered in this project yet.".into()
                } else {
                    rows.join("\n")
                },
            )
        }
        PeerAction::Join { harness, session } => {
            let harness = active_harness::canonical_id(&harness)?;
            ensure!(
                actor.is_none_or(|actor| actor == harness),
                "actor and peer harness differ"
            );
            let peer = create::register(&mail, &ctx.cwd, &harness, &session)?;
            print(
                json!({"peer":peer,"inbox_directory":mail.pending_dir(&peer)?,"receive_modes":true,"receive_thread":true,"receive_attempts":true}),
                format!(
                    "Your StateRoot peer address is {} ({})",
                    peer.address,
                    location(&peer)
                ),
            )
        }
        PeerAction::BindKimiWeb { port } => {
            let peer = own()?;
            super::peer_kimi_web::bind(&mail, &ctx.cwd, &peer, port).await?;
            print(
                json!({"address":peer.address,"harness":"kimi","session":peer.session,"port":port}),
                format!(
                    "Kimi Web wake enabled for {} ({})",
                    peer.address,
                    location(&peer)
                ),
            )
        }
        PeerAction::BindCodex { socket } => {
            #[cfg(unix)]
            {
                let peer = own()?;
                super::peer_codex::bind(&mail, &ctx.cwd, &peer, &socket).await?;
                print(
                    json!({"address":peer.address,"harness":"codex","session":peer.session}),
                    format!(
                        "Codex wake enabled for {} ({})",
                        peer.address,
                        location(&peer)
                    ),
                )
            }
            #[cfg(not(unix))]
            {
                let _ = socket;
                anyhow::bail!("The Codex peer transport requires a Unix host");
            }
        }
        PeerAction::CodexLauncher { .. } | PeerAction::CodexHost { .. } => {
            anyhow::bail!("Codex peer launcher unavailable")
        }
        action
        @ (PeerAction::Ask { .. } | PeerAction::Notify { .. } | PeerAction::Reply { .. }) => {
            let sender = own()?;
            let destination = if let PeerAction::Notify {
                to_project: Some(dir),
                ..
            } = &action
            {
                let entry = stateroot_core::config::lookup_project(&ctx.config_dir, dir)?.context(
                    "destination is not registered; select its directory from stateroot projects",
                )?;
                let recipient_mail = Mailbox::open(dir)?;
                ensure!(
                    recipient_mail.project_id() == entry.project_id,
                    "destination project identity differs from its registration"
                );
                Some((dir.clone(), recipient_mail))
            } else {
                None
            };
            let delivery_mail = destination.as_ref().map_or(&mail, |(_, target)| target);
            let one_way = matches!(action, PeerAction::Notify { .. });
            let (msg, kind) = match action {
                PeerAction::Ask {
                    to,
                    question: text,
                    mode,
                    request_id,
                }
                | PeerAction::Notify {
                    to,
                    text,
                    mode,
                    request_id,
                    ..
                } => {
                    let id = request_id.unwrap_or_else(uuid::Uuid::now_v7);
                    let message = if destination.is_some() {
                        delivery_mail.notify_from_project(&mail, &sender, &to, &text, id, mode)?
                    } else {
                        mail.start(
                            &sender,
                            &mail.resolve_request(&sender, id, &to)?,
                            &text,
                            id,
                            mode,
                            one_way,
                        )?
                    };
                    (message, if one_way { "notice" } else { "question" })
                }
                PeerAction::Reply {
                    thread,
                    answer,
                    mode,
                } => (
                    mail.reply_with_mode(&sender, &thread, &answer, mode)?,
                    "reply",
                ),
                _ => unreachable!(),
            };
            let wake = wake_receipt(delivery_mail, &msg, true).await;
            let delivery = delivery_mail.delivery(&msg)?;
            let mut data = json!(msg);
            data["native"] = json!(delivery.native);
            data["delivery_state"] = json!(delivery.state);
            data["presented"] = json!(delivery.presented);
            if delivery.native.is_none() && !delivery.presented {
                data["wake_detail"] = json!(wake.trim());
            }
            let mut summary = format!("Recorded {kind} {} for {}{wake}", msg.thread, msg.to);
            if let Some((dir, _)) = destination {
                summary.push_str(&format!(
                    "\nInspect this exchange with peer show in {}.",
                    dir.display()
                ));
                data["destination_checkout"] = json!(dir);
            }
            print(data, summary)
        }
        PeerAction::Inbox { session, limit } => {
            let across_forks = session.is_some();
            let (peers, scope) = if let Some(session) = &session {
                let harness = actor.context("supply the session's harness with --actor")?;
                ensure!(
                    !session.trim().is_empty() && session != "unknown",
                    "supply an exact native session ID"
                );
                let peers = mail
                    .peers()?
                    .into_iter()
                    .filter(|p| p.harness == harness && p.session == *session)
                    .collect();
                (
                    peers,
                    format!("{harness} session {session} across this project and its forks"),
                )
            } else {
                let peer = own()?;
                let scope = format!("{} (session {})", location(&peer), peer.session);
                (vec![peer], scope)
            };
            let limit = limit.unwrap_or(usize::MAX);
            if limit == 0 {
                return print(json!([]), "No messages requested (--limit 0).".into());
            }
            let mut messages = Vec::new();
            for peer in &peers {
                let pending = mail.inbox(peer, limit)?;
                if pending.is_empty() {
                    continue;
                }
                let checkout = if across_forks {
                    mail.checkout(peer).ok()
                } else {
                    None
                };
                messages.extend(pending.into_iter().map(|m| (peer, checkout.clone(), m)));
            }
            if peers.len() > 1 {
                messages.sort_by_cached_key(|(_, _, m)| {
                    chrono::DateTime::parse_from_rfc3339(&m.sent_at).ok()
                });
                messages.truncate(limit);
            }
            if messages.is_empty() {
                return print(json!([]), format!("No pending messages for {scope}."));
            }
            let mut items = Vec::new();
            let mut notices = Vec::new();
            for (peer, checkout, m) in messages {
                let notice = notice(&m);
                let mut item = json!({"thread":m.thread,"kind":m.kind,"from":m.from.address,"to":m.to,"notice":notice,"mode":m.mode,"one_way":m.one_way});
                if let Some(project) = &m.from_project {
                    item["from_project"] = json!(project);
                    item["from"] = json!(project.sender.address);
                }
                if across_forks {
                    item["fork"] = json!(peer.fork);
                    item["checkout"] = json!(checkout);
                    let directory = checkout.map_or_else(
                        || "checkout unavailable".into(),
                        |p| p.display().to_string(),
                    );
                    notices.push(format!(
                        "For {} ({}) in {directory}\n{notice}",
                        location(peer),
                        peer.address
                    ));
                } else {
                    notices.push(notice);
                }
                items.push(item);
            }
            print(json!(items), notices.join("\n\n"))
        }
        PeerAction::Ack { thread } => {
            mail.acknowledge(&own()?, &thread)?;
            print(
                json!({"thread":thread,"presented":true}),
                format!("Acknowledged {thread}"),
            )
        }
        PeerAction::Show { thread } => {
            let mut exchange = mail.thread(&thread)?;
            describe_hook_delivery(&mail, &mut exchange.question);
            if let Some(reply) = &mut exchange.reply {
                describe_hook_delivery(&mail, reply);
            }
            let status = if exchange.reply.is_some() {
                "answered"
            } else if exchange.question.presented {
                "presented"
            } else {
                "queued"
            };
            let q = &exchange.question.message;
            let mut body = format!(
                "{thread} ({status})\n{} from {} ({})\n{}",
                if q.one_way { "Notice" } else { "Question" },
                message_source(q),
                delivery_label(&exchange.question),
                q.text
            );
            if let Some(a) = &exchange.reply {
                let delivery = delivery_label(a);
                body.push_str(&format!(
                    "\n\nReply from {} ({delivery})\n{}",
                    location(&a.message.from),
                    a.message.text
                ));
            }
            print(
                json!({"status":status,"question":exchange.question,"reply":exchange.reply}),
                body,
            )
        }
    }
}

fn describe_hook_delivery(mail: &Mailbox, delivery: &mut stateroot_core::peers::Delivery) {
    if delivery.state == "queued"
        && matches!(
            delivery.wake_detail.as_deref(),
            None | Some(WAKE_NOT_CONFIRMED)
        )
    {
        if let Ok(peer) = mail.resolve_recipient(&delivery.message.to) {
            if let Some(detail) = hook_delivery_detail(&peer.harness) {
                delivery.wake_detail = Some(detail.into());
            }
        }
    }
}

fn delivery_label(delivery: &stateroot_core::peers::Delivery) -> String {
    let mut text = format!("{}, requested {}", delivery.state, delivery.message.mode);
    if let Some(native) = &delivery.native {
        text.push_str(&format!(", via {}", native.route));
        if let Some(mode) = native.effective_mode {
            text.push_str(&format!(", effective {mode}"));
        }
    }
    if let Some(detail) = &delivery.wake_detail {
        text.push_str(&format!(", {detail}"));
    }
    text
}
