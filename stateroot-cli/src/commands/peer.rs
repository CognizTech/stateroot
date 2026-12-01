use super::{active_harness, Ctx};
use crate::cli::{PeerAction, PeerArgs};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use stateroot_core::peers::{Kind, Mailbox, Message, Peer};
use std::io::{BufRead, Write};
use std::path::Path;

/// Digest scheduling can fall back to a message ID or a minted cwd-based
/// identity. Those values cannot distinguish independently open conversations.
pub(super) fn observed(
    project: &Path,
    harness: &str,
    payload: &Value,
) -> Result<Option<(Mailbox, Peer)>> {
    // Native child callbacks can carry their parent's session ID.
    if payload["parent_session_id"]
        .as_str()
        .is_some_and(|id| !id.is_empty())
        || (matches!(harness, "claude-code" | "codex")
            && payload["agent_id"]
                .as_str()
                .is_some_and(|id| !id.is_empty()))
    {
        return Ok(None);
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
    let Some(id) = id
        .map(str::trim)
        .filter(|id| !id.is_empty() && *id != "unknown" && !id.starts_with("anon-"))
    else {
        return Ok(None);
    };
    let mail = Mailbox::open(project)?;
    let peer = mail.join(harness, id)?;
    Ok(Some((mail, peer)))
}

fn location(peer: &Peer) -> String {
    match &peer.fork {
        Some(fork) => format!("{} on fork {fork}", peer.harness),
        None => format!("{} on trunk", peer.harness),
    }
}

/// The stored text remains available verbatim through peer show.
pub(super) fn notice(message: &Message) -> String {
    let (kind, action) = match message.kind {
        Kind::Question => ("question", "reply"),
        Kind::Reply => ("reply", "ack"),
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
    let mut text = format!(
        "StateRoot peer {kind} from {}{source}{plan}\n{body}",
        location(&message.from)
    );
    if end < message.text.len() {
        text.push_str(&format!(
            "\nFull text: stateroot peer show {}",
            message.thread
        ));
    }
    text.push_str(&format!(
        "\nstateroot peer {action} {}{} --as {}",
        message.thread,
        if message.kind == Kind::Question {
            " '<answer>'"
        } else {
            ""
        },
        message.to
    ));
    text
}

async fn wake_receipt(mail: &Mailbox, msg: &Message) -> String {
    async fn wake(mail: &Mailbox, msg: &Message) -> Result<Option<&'static str>> {
        #[cfg(unix)]
        if let Some(receipt) = super::peer_codex::wake(mail, msg).await? {
            return Ok(Some(receipt));
        }
        super::peer_kimi_web::wake(mail, msg).await
    }
    match wake(mail, msg).await {
        Ok(Some(receipt)) => format!("\n{receipt}"),
        Ok(None) => "\nQueued for the receiving session. No native wake was confirmed.".into(),
        Err(error) => {
            eprintln!("Peer message retained in its inbox. Wake unavailable: {error:#}");
            String::new()
        }
    }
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
        PeerAction::Receive => {
            let peer = own()?;
            let Some(_presentation) = mail.try_presentation(&peer)? else {
                return Ok(());
            };
            let Some(message) = mail.inbox(&peer, 1)?.pop() else {
                return Ok(());
            };
            let offered =
                json!({"thread":message.thread,"to":message.to,"notice":notice(&message)});
            let mut stdout = std::io::stdout().lock();
            writeln!(stdout, "{offered}")?;
            stdout.flush()?;
            let mut confirmed = String::new();
            if std::io::stdin().lock().read_line(&mut confirmed)? > 0 {
                ensure!(
                    confirmed.trim_end() == message.thread,
                    "peer receipt does not match the offered message"
                );
                mail.acknowledge(&peer, &message.thread)?;
            }
            Ok(())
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
            let peer = mail.join(&harness, &session)?;
            print(
                json!({"peer":peer,"inbox_directory":mail.pending_dir(&peer)?}),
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
        PeerAction::Ask {
            to,
            question,
            request_id,
        } => {
            let msg = mail.ask(
                &own()?,
                &to,
                &question,
                request_id.unwrap_or_else(uuid::Uuid::now_v7),
            )?;
            let wake = wake_receipt(&mail, &msg).await;
            print(
                json!(msg),
                format!("Recorded question {} for {}{wake}", msg.thread, msg.to),
            )
        }
        PeerAction::Reply { thread, answer } => {
            let msg = mail.reply(&own()?, &thread, &answer)?;
            let wake = wake_receipt(&mail, &msg).await;
            print(
                json!(msg),
                format!("Recorded reply to {} for {}{wake}", msg.thread, msg.to),
            )
        }
        PeerAction::Inbox { limit } => {
            let messages = mail.inbox(&own()?, limit.unwrap_or(usize::MAX))?;
            let notices = messages.iter().map(notice).collect::<Vec<_>>();
            let items=messages.iter().zip(&notices).map(|(m,n)| json!({"thread":m.thread,"kind":m.kind,"from":m.from.address,"to":m.to,"notice":n})).collect::<Vec<_>>();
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
            let exchange = mail.thread(&thread)?;
            let status = if exchange.reply.is_some() {
                "answered"
            } else if exchange.question.presented {
                "presented"
            } else {
                "queued"
            };
            let q = &exchange.question.message;
            let mut body = format!(
                "{thread} ({status})\nQuestion from {}\n{}",
                location(&q.from),
                q.text
            );
            if let Some(a) = &exchange.reply {
                let delivery = if a.presented { "presented" } else { "queued" };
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
