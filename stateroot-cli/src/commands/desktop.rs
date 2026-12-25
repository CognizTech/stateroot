//! A desktop runtime can expose a native conversation without invoking
//! lifecycle hooks. Reuse the normal checkout mailbox and resume path.
use super::Ctx;
use anyhow::{ensure, Context, Result};
use stateroot_core::{
    harness_install::registry,
    local_store, observations,
    peers::{Mailbox, Peer},
};
use std::io::{Read, Write};

pub fn resolve_harness(request: Option<&str>) -> Option<&str> {
    if matches!(request, None | Some("codebuddy"))
        && std::env::var_os("WORKBUDDY_CONFIG_DIR").is_some_and(|v| !v.is_empty())
        && std::env::var_os("CODEBUDDY_SESSION_ID").is_some()
    {
        return Some("workbuddy");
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
    if harness == Some("workbuddy") {
        if let Some(id) = std::env::var("CODEBUDDY_SESSION_ID")
            .ok()
            .filter(|id| uuid::Uuid::parse_str(id).is_ok())
        {
            ensure!(
                supplied.is_none_or(|s| s == id),
                "requested session differs from this WorkBuddy conversation"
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
    let peer = Mailbox::open(&ctx.cwd)?.session_peer(&name, &id)?;
    Ok(Some(serde_json::json!({
        "harness":name,"session":id,"os":std::env::consts::OS,
        "peer":peer.map(|p|p.address),
        "hook_delivery":digest_delivery::session_delivery(&ctx.cwd,adapter,&id,DeliveryChannel::Hook),
        "explicit_resume":digest_delivery::session_delivery(&ctx.cwd,adapter,&id,DeliveryChannel::Resume),
        "last_capture":observations::session_capture(&ctx.cwd,adapter,&id)?,
        "snapshot_pending":stateroot_core::roots::pending_snapshot(&ctx.cwd)?.is_some()
    })))
}
