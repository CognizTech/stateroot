use crate::commands::Ctx;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use stateroot_core::peers::{
    project::{ProjectQuestion, ProjectReply},
    DeliveryMode, LinkInput, Mailbox, Message, Peer,
};
use std::path::Path;
use uuid::Uuid;

async fn wake_text(mail: &Mailbox, msg: &Message, created: bool) -> Result<String> {
    if created {
        Ok(super::wake_receipt(mail, msg, true).await)
    } else {
        Ok(mail
            .delivery(msg)?
            .wake_detail
            .map(|detail| format!("\n{detail}"))
            .unwrap_or_default())
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn ask(
    ctx: &Ctx,
    source: &Mailbox,
    sender: &Peer,
    dir: &Path,
    to: &str,
    text: &str,
    plan: Option<&str>,
    mode: DeliveryMode,
    request_id: Option<Uuid>,
    links: Option<LinkInput>,
    attach: &[std::path::PathBuf],
) -> Result<(Value, String)> {
    ensure!(
        plan.is_none(),
        "cross-project questions cannot carry a plan"
    );
    ensure!(
        links.is_none(),
        "cross-project questions cannot declare local exchange links"
    );
    let entry = stateroot_core::config::lookup_project(&ctx.config_dir, dir)?
        .context("destination is not registered; select its directory from stateroot projects")?;
    let destination = Mailbox::open(dir)?;
    ensure!(
        destination.project_id() == entry.project_id,
        "destination project identity differs from its registration"
    );
    source
        .require_registered_owner(&ctx.config_dir)
        .context("source project is not registered uniquely for this checkout")?;
    destination.require_registered_owner(&ctx.config_dir)?;
    let id = request_id.unwrap_or_else(Uuid::now_v7);
    let ProjectQuestion {
        message: msg,
        created,
    } = destination.ask_from_project_report(source, sender, to, text, id, mode, attach)?;
    let wake = wake_text(&destination, &msg, created).await?;
    let delivery = destination.delivery(&msg)?;
    let mut data = json!(msg);
    data["native"] = json!(delivery.native);
    data["delivery_state"] = json!(delivery.state);
    data["presented"] = json!(delivery.presented);
    if delivery.native.is_none() && !delivery.presented {
        data["wake_detail"] = json!(wake.trim());
    }
    data["destination_checkout"] = json!(dir);
    let summary = format!(
        "Recorded question {} for {}{wake}\nInspect this exchange with peer show in {}.",
        msg.thread,
        msg.to,
        dir.display()
    );
    Ok((data, summary))
}

pub(super) async fn reply(
    ctx: &Ctx,
    destination: &Mailbox,
    sender: &Peer,
    thread: &str,
    answer: &str,
    mode: DeliveryMode,
    attach: &[std::path::PathBuf],
) -> Result<Option<(Value, String)>> {
    let Some(ProjectReply {
        message: msg,
        origin,
        created,
    }) = destination.reply_from_project(&ctx.config_dir, sender, thread, answer, mode, attach)?
    else {
        return Ok(None);
    };
    #[cfg(unix)]
    super::super::peer_codex::acknowledged(destination, sender, thread).await;
    let wake = wake_text(&origin, &msg, created).await?;
    let delivery = origin.delivery(&msg)?;
    let mut data = json!(msg);
    data["native"] = json!(delivery.native);
    data["delivery_state"] = json!(delivery.state);
    data["presented"] = json!(delivery.presented);
    if delivery.native.is_none() && !delivery.presented {
        data["wake_detail"] = json!(wake.trim());
    }
    let summary = format!("Recorded reply {} for {}{wake}", msg.thread, msg.to);
    Ok(Some((data, summary)))
}
