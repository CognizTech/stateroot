//! Structured peer tools share the CLI's dispatch and mailbox checks. MCP
//! clientInfo and tool arguments alone cannot select another native session.
use super::{desktop, peer, Ctx};
use crate::cli::{PeerAction, PeerLinks};
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use stateroot_core::{
    peers::{DeliveryMode, Mailbox, Peer},
    sync_engine::ignore::IgnoreRules,
};
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Send {
    action: String,
    text: String,
    to: Option<String>,
    thread: Option<String>,
    to_project: Option<PathBuf>,
    request_id: Option<String>,
    #[serde(default)]
    mode: DeliveryMode,
    #[serde(default)]
    attach: Vec<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Receive {
    thread: String,
    index: Option<usize>,
    out: Option<PathBuf>,
}

fn caller_peer(mail: &Mailbox, caller: &str) -> Result<Peer> {
    let harness = desktop::resolve_harness(Some(caller)).context("unknown native harness")?;
    let session = peer::native_session(harness).context(
        "No native session binding for this MCP host. Use stateroot peer in the agent session.",
    )?;
    let peer = mail.session_peer(harness, &session)?.context(
        "This native session is not registered here. Join the project with stateroot peer join.",
    )?;
    mail.own(&peer.address, Some(harness)).map_err(Into::into)
}

// MCP does not confer the host shell's general file access. The CLI remains
// available when the user has explicitly selected a file outside the project.
fn file(root: &Path, path: &Path, output: bool) -> Result<PathBuf> {
    let root = root.canonicalize()?;
    let mut full = root.clone();
    let mut parts = path.components().peekable();
    let ignore = IgnoreRules::load(&root);
    ensure!(parts.peek().is_some(), "supply a project-relative file");
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else {
            anyhow::bail!("expected a project-relative path without traversal")
        };
        let name = name.to_str().context("invalid file name")?;
        ensure!(
            !name.starts_with('.') && !name.contains([':', '\\']),
            "private or invalid path"
        );
        full.push(name);
        let end = parts.peek().is_none();
        if !output {
            let rel = full
                .strip_prefix(&root)?
                .to_string_lossy()
                .replace('\\', "/");
            ensure!(
                !ignore.is_ignored(&rel, !end),
                "ignored file cannot be attached via MCP"
            );
        }
        if !end || !output {
            let info = full
                .symlink_metadata()
                .context("attachment path unavailable")?;
            ensure!(
                if end { info.is_file() } else { info.is_dir() },
                "expected a regular path without links"
            );
        }
    }
    Ok(full)
}

pub(super) async fn call(ctx: &Ctx, caller: &str, name: &str, args: &Value) -> Result<Value> {
    ctx.require_project()?;
    let mail = Mailbox::open(&ctx.cwd)?;
    let sender = caller_peer(&mail, caller)?;
    if name == "peer_attachment" {
        let Receive { thread, index, out } = serde_json::from_value(args.clone())?;
        let leg = mail
            .delivery_by_thread(&sender, &thread)?
            .context("no matching delivery to this session")?;
        return match (index, out) {
            (None, None) => Ok(json!({"thread":thread, "attachments":leg.message.attachments})),
            (Some(index), Some(out)) => {
                let output = file(&ctx.cwd, &out, true)?;
                let attachment = mail.fetch_attachment(&sender, &thread, index, &output)?;
                Ok(json!({"thread":thread,"attachment":attachment,"out":out}))
            }
            _ => anyhow::bail!("provide both index and out to fetch, or omit both to list"),
        };
    }
    let Send {
        action,
        text,
        to,
        thread,
        to_project,
        request_id,
        mode,
        attach,
    } = serde_json::from_value(args.clone())?;
    let request_id = request_id
        .as_deref()
        .map(Uuid::parse_str)
        .transpose()
        .context("invalid request ID")?;
    let attach = attach
        .iter()
        .map(|p| file(&ctx.cwd, p, false))
        .collect::<Result<Vec<_>>>()?;
    let links = PeerLinks::default();
    let action = match (action.as_str(),to,thread) {
        ("ask", Some(to), None) => PeerAction::Ask { to, question: text, mode, request_id, to_project, plan: None, links, attach },
        ("notify", Some(to), None) => PeerAction::Notify { to, text, mode, request_id, to_project, links, attach },
        ("reply", None, Some(thread)) if to_project.is_none() && request_id.is_none() =>
            PeerAction::Reply { thread, answer:text, mode, attach },
        _ => anyhow::bail!("ask and notify require a recipient. Reply requires only the original thread, without a target or new request ID."),
    };
    let (mut data, _) = peer::send_action(ctx, &mail, sender, action).await?;
    if let Some(object) = data.as_object_mut() {
        object.remove("destination_checkout");
    }
    Ok(data)
}
