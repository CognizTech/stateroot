//! Read a group without consuming anyone's pending deliveries. The owning
//! agent interprets the messages. Only explicit links expand the selection.
use super::{delivery_label, message_source, Kind, Mailbox, Peer};
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::collections::BTreeSet;

pub(super) fn inspect(
    mail: &Mailbox,
    viewer: Option<&Peer>,
    seeds: Vec<String>,
    limit: usize,
    follow: bool,
) -> Result<(Value, String)> {
    ensure!(
        (1..=100).contains(&limit),
        "--limit must be between 1 and 100"
    );
    let mut seen = BTreeSet::new();
    let seeds: Vec<_> = seeds
        .into_iter()
        .filter(|id| seen.insert(id.clone()))
        .collect();
    ensure!(seeds.len() <= limit, "explicit exchanges exceed --limit");
    let (selected, truncated) = if follow {
        mail.related_threads(&seeds, limit)?
    } else {
        (seeds, false)
    };
    let mut deliveries = Vec::new();
    for thread in &selected {
        let exchange = mail.thread(thread)?;
        let message = &exchange.question.message;
        if let Some(peer) = viewer {
            ensure!(
                peer.address == message.to || peer.address == message.from.address,
                "the selected peer is not a participant in {thread}"
            );
        }
        deliveries.push((exchange.question, exchange.reply.is_some()));
        if let Some(reply) = exchange.reply {
            deliveries.push((reply, true));
        }
    }
    deliveries.sort_by(|(a, _), (b, _)| {
        let (a, b) = (&a.message, &b.message);
        a.sent_at
            .cmp(&b.sent_at)
            .then_with(|| a.thread.cmp(&b.thread))
            .then_with(|| (a.kind == Kind::Reply).cmp(&(b.kind == Kind::Reply)))
    });
    let mut items = Vec::new();
    let mut text = Vec::new();
    let mut outstanding = Vec::new();
    for (delivery, answered) in deliveries {
        let msg = &delivery.message;
        let answer_requested = msg.kind == Kind::Question && !msg.one_way && !answered;
        if answer_requested {
            outstanding.push(msg.thread.clone());
        }
        let role = match msg.kind {
            Kind::Reply => "reply",
            Kind::Question if msg.one_way => "notice",
            Kind::Question => "question",
        };
        let links = msg.effective_links();
        let relation = links
            .as_ref()
            .and_then(|l| l.responds_to.as_ref().zip(l.relation))
            .map(|(parent, kind)| format!(" · {kind} of {parent}"))
            .unwrap_or_default();
        let action = if answer_requested {
            " · answer requested"
        } else {
            ""
        };
        let body = msg
            .text
            .lines()
            .map(|line| format!("> {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        text.push(format!(
            "{} · {} · {}{relation}{action}\n{} → {}\n{body}",
            msg.thread,
            role,
            delivery_label(&delivery),
            message_source(msg),
            msg.to
        ));
        items.push(json!({
            "thread":msg.thread, "role":role, "links":links, "delivery":delivery,
            "answer_requested":answer_requested, "requires_ack":!delivery.presented,
            "recipient":msg.to, "source":format!("stateroot peer show {}",msg.thread)
        }));
    }
    if truncated {
        text.push("Partial group. Inspect the linked exchange IDs or raise --limit.".into());
    }
    Ok((
        json!({
            "schema":"stateroot.peer.brief.v1","project_id":mail.project_id(),
            "exchange_count":selected.len(),"message_count":items.len(),"truncated":truncated,
            "items":items,"outstanding_decisions":outstanding
        }),
        text.join("\n\n"),
    ))
}
