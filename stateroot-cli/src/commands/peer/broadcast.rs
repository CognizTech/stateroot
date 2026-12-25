//! Freeze the audience before creating ordinary recipient-specific exchanges.
use super::{recipient, wake_receipt, Ctx, Mailbox, Peer};
use anyhow::{ensure, Context, Result};
use futures_util::{stream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use stateroot_core::{peers::DeliveryMode, safe_io};
use std::{collections::BTreeMap, fs, path::PathBuf};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
pub(super) struct Group {
    selectors: Vec<String>,
    digest: String,
    ask: bool,
    mode: DeliveryMode,
    // Separate UUIDs keep replies and native transport deduplication independent.
    recipients: BTreeMap<String, String>,
}

type Errors = BTreeMap<String, String>;

fn path(mail: &Mailbox, sender: &Peer, id: Uuid) -> Result<PathBuf> {
    Ok(mail
        .pending_dir(sender)?
        .parent()
        .context("missing sender mailbox")?
        .join("broadcasts")
        .join(format!("{id}.json")))
}

impl Group {
    pub(super) fn load(mail: &Mailbox, sender: &Peer, id: Uuid) -> Result<Self> {
        let bytes =
            fs::read(path(mail, sender, id)?).context("broadcast unavailable for this sender")?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn prepare(
        ctx: &Ctx,
        mail: &Mailbox,
        sender: &Peer,
        id: Uuid,
        mut selectors: Vec<String>,
        text: &str,
        ask: bool,
        mode: DeliveryMode,
    ) -> Result<Self> {
        ensure!(!text.trim().is_empty(), "broadcast needs a message");
        selectors.sort();
        selectors.dedup();
        let digest = format!("{:x}", Sha256::digest(text.as_bytes()));
        let file = path(mail, sender, id)?;
        fs::create_dir_all(file.parent().context("missing broadcast directory")?)?;
        let _guard = safe_io::ResourceLock::acquire(file.with_extension("lock"))?;
        if file.try_exists()? {
            let group = Self::load(mail, sender, id)?;
            ensure!(
                group.selectors == selectors
                    && group.digest == digest
                    && group.mode == mode
                    && group.ask == ask,
                "broadcast {id} already has a different audience, message or mode"
            );
            return Ok(group);
        }

        let mut sessions = BTreeMap::new();
        let mut recipients = BTreeMap::new();
        for selector in &selectors {
            let peer = recipient(ctx, mail, selector)
                .with_context(|| format!("cannot resolve {selector}"))?;
            ensure!(
                peer.harness != sender.harness || peer.session != sender.session,
                "{selector} is your own session"
            );
            let address = sessions
                .entry((peer.harness, peer.session))
                .or_insert_with(|| peer.address.clone());
            ensure!(
                *address == peer.address,
                "same conversation selected on two checkouts. Choose one address"
            );
            recipients
                .entry(peer.address)
                .or_insert_with(|| Uuid::now_v7().to_string());
        }
        ensure!(
            recipients.len() >= 2,
            "select at least two distinct sessions or use peer notify / ask"
        );
        let group = Self {
            selectors,
            digest,
            ask,
            mode,
            recipients,
        };
        safe_io::atomic_replace_json(&file, &serde_json::to_value(&group)?)?;
        Ok(group)
    }

    pub(super) async fn send(&self, mail: &Mailbox, sender: &Peer, text: &str) -> Errors {
        let mut errors = Errors::new();
        let mut pending = Vec::new();
        // Make all inboxes durable before waiting on any slow native client.
        for (address, request) in &self.recipients {
            let mut enqueue = || -> Result<()> {
                let msg = mail.start(
                    sender,
                    address,
                    text,
                    Uuid::parse_str(request)?,
                    self.mode,
                    !self.ask,
                )?;
                if mail.delivery(&msg)?.state == "queued" {
                    pending.push(msg);
                }
                Ok(())
            };
            if let Err(error) = enqueue() {
                errors.insert(address.clone(), error.to_string());
            }
        }
        stream::iter(pending)
            .for_each_concurrent(4, |msg| async move {
                wake_receipt(mail, &msg, true).await;
            })
            .await;
        errors
    }

    pub(super) fn report(&self, mail: &Mailbox, id: Uuid, errors: &Errors) -> (Value, String) {
        let mut rows = Vec::new();
        let mut lines = Vec::new();
        for (address, request) in &self.recipients {
            let thread = format!("{}@{address}", request.replace('-', ""));
            let mut row = json!({"address":address,"thread":thread});
            let state = match mail.thread(&thread) {
                Ok(exchange) => {
                    let delivery = exchange.question;
                    row["presented"] = json!(delivery.presented);
                    row["wake_detail"] = json!(delivery.wake_detail);
                    row["native"] = json!(delivery.native);
                    if exchange.reply.is_some() {
                        "answered"
                    } else {
                        delivery.state
                    }
                }
                Err(error) => {
                    row["error"] = json!(error.to_string());
                    "unavailable"
                }
            };
            if let Some(reason) = errors.get(address) {
                row["error"] = json!(reason);
            }
            row["status"] = json!(state);
            let detail = row["error"]
                .as_str()
                .or_else(|| row["wake_detail"].as_str())
                .unwrap_or("");
            lines.push(format!("{state}  {thread}  {detail}"));
            rows.push(row);
        }
        (
            json!({"request_id":id.to_string(),"ask":self.ask,"mode":self.mode,"recipients":rows}),
            lines.join("\n"),
        )
    }
}
