//! A desktop runtime can expose a native conversation without invoking
//! lifecycle hooks. Reuse the normal checkout mailbox and resume path.
use super::Ctx;
use anyhow::{ensure, Context, Result};
use stateroot_core::{
    harness_install::{self, paths, registry},
    local_store, observations,
    peers::{Mailbox, Peer},
};
use std::io::{Read, Write};

pub(super) fn buddy_runtime() -> Option<&'static str> {
    paths::buddy_runtime(&harness_install::home_dir().ok()?)
}

pub(super) fn buddy_session() -> Option<String> {
    std::env::var("CODEBUDDY_SESSION_ID")
        .ok()
        .filter(|id| uuid::Uuid::parse_str(id).is_ok_and(|u| !u.is_nil()))
}

/// Old installs can have a CodeBuddy command inside WorkBuddy's settings.
/// Prefer an exact native transcript over inherited process environment.
/// Do not read transcript contents, merge peers or rewrite old observations.
pub(super) fn buddy_hook(
    configured: &'static str,
    event: &str,
    payload: &mut serde_json::Value,
) -> &'static str {
    let runtime = buddy_runtime();
    let supplied = super::peer::observed_session(configured, payload);
    let transcript_owner = (|| {
        let path = std::path::Path::new(payload["transcript_path"].as_str()?);
        if !path.is_absolute()
            || path.file_stem()?.to_str()? != supplied?
            || path.extension()?.to_str()? != "jsonl"
        {
            return None;
        }
        let home = harness_install::home_dir().ok()?;
        let owns = |root: std::path::PathBuf| {
            let projects = root.join("projects");
            path.starts_with(&projects)
                && path.is_file()
                && projects
                    .canonicalize()
                    .is_ok_and(|dir| path.canonicalize().is_ok_and(|file| file.starts_with(dir)))
        };
        match (
            owns(paths::workbuddy_root(&home)),
            owns(paths::codebuddy_root(&home)),
        ) {
            (true, false) => Some("workbuddy"),
            (false, true) => Some("codebuddy"),
            _ => None,
        }
    })();
    let owner = transcript_owner.unwrap_or_else(|| {
        if configured == "codebuddy"
            && runtime == Some("workbuddy")
            && (buddy_session().is_some()
                || paths::agent_config_home(std::env::var_os(paths::ENV_CODEBUDDY_CONFIG_DIR))
                    .is_some())
        {
            "workbuddy"
        } else {
            configured
        }
    });
    // Generation IDs identify individual turns. They must never split a
    // conversation, or promote a child callback to the parent's mailbox.
    if payload.is_object()
        && !matches!(
            event,
            "subagent_start" | "subagent_stop" | "SubagentStart" | "SubagentStop"
        )
        && payload["agent_id"].is_null()
        && payload["parent_session_id"].is_null()
    {
        let id = supplied.map(str::to_owned).or_else(|| {
            ((runtime == Some(owner) || (runtime.is_none() && owner == "workbuddy"))
                && [
                    "session_id",
                    "sessionId",
                    "conversation_id",
                    "conversationId",
                    "composerId",
                    "session",
                ]
                .iter()
                .all(|k| payload[*k].is_null()))
            .then(buddy_session)
            .flatten()
        });
        if let Some(id) = id {
            payload["session_id"] = id.into();
        }
    }
    owner
}

pub fn resolve_harness(request: Option<&str>) -> Option<&str> {
    if request == Some("workbuddy-ai") {
        return Some("workbuddy");
    }
    if matches!(request, None | Some("codebuddy")) && buddy_session().is_some() {
        if let Some(owner) = buddy_runtime() {
            return Some(owner);
        }
    }
    if matches!(request, None | Some("codex" | "codex_work_desktop")) && registry::codex_work() {
        Some("chatgpt-work")
    } else {
        request
    }
}

pub fn work_thread() -> Option<String> {
    if !registry::codex_work() {
        return None;
    }
    std::env::var("CODEX_THREAD_ID")
        .ok()
        .filter(|s| uuid::Uuid::parse_str(s).is_ok())
}

pub fn session(harness: Option<&str>, supplied: Option<&str>) -> Result<Option<String>> {
    if let Some(id) = supplied {
        ensure!(harness.is_some(), "--session requires a harness");
        ensure!(
            !id.trim().is_empty() && id.trim() == id && id != "unknown" && !id.starts_with("anon-"),
            "provide an exact native session id"
        );
    }
    if matches!(harness, Some("workbuddy" | "codebuddy")) {
        if let Some(id) = buddy_session() {
            if let Some(owner) = buddy_runtime() {
                ensure!(
                    Some(owner) == harness,
                    "this native session belongs to {owner}; use --harness {owner}"
                );
            }
            ensure!(
                supplied.is_none_or(|s| s == id),
                "requested session differs from this native conversation"
            );
            return Ok(Some(id));
        }
    }
    if harness == Some("chatgpt-work") {
        if let Some(thread) = work_thread() {
            ensure!(
                supplied.is_none_or(|s| s == thread),
                "requested session differs from this ChatGPT Work thread"
            );
            return Ok(Some(thread));
        }
    }
    Ok(supplied.map(str::to_owned))
}

pub struct Attachment {
    mail: Mailbox,
    peer: Peer,
}

pub fn attach(
    ctx: &Ctx,
    harness: &str,
    session: Option<&str>,
    prompt_stdin: bool,
) -> Result<Option<Attachment>> {
    let Some(id) = session else {
        return Ok(None);
    };
    let mail = match Mailbox::open(&ctx.cwd) {
        Ok(mail) => mail,
        Err(error) => {
            eprintln!(
                "StateRoot desktop inbox unavailable: {error}. Continuing with the project digest."
            );
            return Ok(None);
        }
    };
    let peer = super::peer::create::register(&mail, &ctx.cwd, harness, id)?;
    if prompt_stdin {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text)?;
        ensure!(
            !text.trim().is_empty(),
            "provide the current user prompt on stdin"
        );
        observations::capture(
            &ctx.cwd,
            observations::CaptureRequest {
                ts: local_store::now_rfc3339(),
                event: "user_prompt_submit".into(),
                harness: harness.into(),
                session_id: Some(id.into()),
                session_identity: "native".into(),
                event_identity: None,
                text,
                kind_hint: Some("prompt".into()),
                tool: None,
                excerpt: None,
                source: None,
                local_payload: None,
                source_status: "agent_supplied".into(),
                meta: Some(serde_json::json!({"channel":"desktop_resume"})),
            },
        )
        .context("capturing the agent-supplied desktop prompt")?;
    }
    Ok(Some(Attachment { mail, peer }))
}

impl Attachment {
    pub fn present(&self) -> Result<()> {
        let mut out = std::io::stdout().lock();
        writeln!(
            out,
            "StateRoot peer {} · {} · session {}",
            self.peer.address, self.peer.harness, self.peer.session
        )?;
        if let Some((_guard, msg)) = self.mail.offer(&self.peer, None)? {
            writeln!(out, "{}", super::peer::native_input(&msg))?;
            out.flush()?;
            self.mail.acknowledge(&self.peer, &msg.thread)?;
        }
        Ok(())
    }
}

pub fn evidence(
    ctx: &Ctx,
    harness: Option<&str>,
    supplied: Option<&str>,
) -> Result<Option<serde_json::Value>> {
    use stateroot_core::digest_delivery::{self, DeliveryChannel};
    let h = resolve_harness(harness);
    let Some(id) = session(h, supplied)? else {
        return Ok(None);
    };
    let name = super::active_harness::canonical_id(h.context("missing harness")?)?;
    let adapter = registry::quirk_any(&name).map_or(name.as_str(), |q| q.id);
    if !local_store::is_stateroot_dir(&ctx.cwd) {
        return Ok(None);
    }
    let mail = Mailbox::open(&ctx.cwd)?;
    let peer = mail.session_peer(&name, &id)?;
    let hook = digest_delivery::session_delivery(&ctx.cwd, adapter, &id, DeliveryChannel::Hook);
    let mut evidence = serde_json::json!({
        "harness":name,"session":id,"os":std::env::consts::OS,
        "peer":peer.map(|p|p.address),
        "hook_delivery":hook,
        "explicit_resume":digest_delivery::session_delivery(&ctx.cwd,adapter,&id,DeliveryChannel::Resume),
        "last_capture":observations::session_capture(&ctx.cwd,adapter,&id)?,
        "snapshot_pending":stateroot_core::roots::pending_snapshot(&ctx.cwd)?.is_some()
    });
    if adapter == "workbuddy" {
        let home = harness_install::home_dir()?;
        let profile = paths::workbuddy_root(&home);
        evidence["workbuddy"] = serde_json::json!({
            "profile":profile,
            "integration_enabled":ctx.config.integrates(adapter),
            "native_hook_observed":hook.is_some(),
            "idle_wake_verified":false,
            "delivery":"next native hook or session-bound resume",
            "separate_codebuddy_peer":mail.session_peer("codebuddy",&id)?.is_some(),
            "note":"A peer registration, manual resume or idle skill reminder does not establish native prompt activity. CodeBuddy history stays separate."
        });
    }
    Ok(Some(evidence))
}
