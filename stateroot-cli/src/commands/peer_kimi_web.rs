//! A bound peer can be woken by the Kimi Web server that hosts its session.
//! The server token is used only on a discovered loopback endpoint.

use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use stateroot_core::{
    harness_install::{home_dir, paths::kimi_code_root_in},
    local_store::find_project_root,
    path_identity::{resolve_existing_dir, same_directory},
    peers::{KimiWebWake, Kind, Mailbox, Message, Peer},
};
use std::{fs, path::Path, time::Duration};

#[cfg(target_os = "linux")]
mod owner;

#[derive(Deserialize)]
struct Instance {
    host: String,
    port: u16,
    heartbeat_at: i64,
    #[cfg(target_os = "linux")]
    #[serde(default)]
    pid: u32,
    #[cfg(target_os = "linux")]
    #[serde(default)]
    server_id: String,
}

fn instances(home: &Path) -> Result<Vec<Instance>> {
    let now = chrono::Utc::now().timestamp_millis();
    Ok(fs::read_dir(home.join("server/instances"))
        .context("no Kimi Web server registry")?
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .filter_map(|entry| fs::read(entry.path()).ok())
        .filter_map(|bytes| serde_json::from_slice::<Instance>(&bytes).ok())
        .filter(|entry| {
            entry.host == "127.0.0.1"
                && (0..=60_000).contains(&now.saturating_sub(entry.heartbeat_at))
        })
        .collect())
}

struct NativeSession {
    session_url: reqwest::Url,
    server_id: String,
    client: reqwest::Client,
    token: String,
}

impl NativeSession {
    async fn connect(home: &Path, port: u16, peer: &Peer, checkout: &Path) -> Result<Self> {
        ensure!(
            peer.harness == "kimi",
            "the addressed peer is not a Kimi session"
        );
        let running = instances(home)?.iter().any(|entry| entry.port == port);
        ensure!(
            running,
            "no current loopback Kimi Web server on port {port}"
        );

        let token =
            fs::read_to_string(home.join("server.token")).context("Kimi Web token unavailable")?;
        let token = token.trim();
        ensure!(!token.is_empty(), "Kimi Web token is empty");
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(1))
            .timeout(Duration::from_secs(6))
            .build()?;
        let base = reqwest::Url::parse(&format!("http://127.0.0.1:{port}/api/v1/"))?;
        let meta = data(client.get(base.join("meta")?).bearer_auth(token)).await?;
        ensure!(
            meta["dangerous_bypass_auth"] == false,
            "Kimi Web requires authenticated access"
        );
        let server_id = meta["server_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .context("missing Kimi Web server identity")?;
        let mut session_url = base;
        session_url
            .path_segments_mut()
            .expect("HTTP has path segments")
            .pop_if_empty()
            .push("sessions")
            .push(&peer.session);
        let session = data(client.get(session_url.clone()).bearer_auth(token)).await?;
        ensure!(
            session["id"] == peer.session && session["archived"] == false,
            "the Kimi server did not return this existing session"
        );
        let cwd = session
            .pointer("/metadata/cwd")
            .and_then(Value::as_str)
            .and_then(|cwd| resolve_existing_dir(Path::new(cwd)))
            .context("missing or inaccessible Kimi session worktree")?;
        let worktree =
            find_project_root(&cwd).context("the Kimi session is outside a StateRoot project")?;
        ensure!(
            same_directory(checkout, &worktree)?,
            "the Kimi Web session belongs to a different worktree"
        );
        Ok(Self {
            session_url,
            server_id: server_id.into(),
            client,
            token: token.into(),
        })
    }
}

async fn data(request: reqwest::RequestBuilder) -> Result<Value> {
    let response = request.send().await.context("Kimi Web request failed")?;
    let status = response.status();
    let envelope: Value = response.json().await.context("invalid Kimi Web response")?;
    ensure!(
        status.is_success() && envelope["code"] == 0,
        "Kimi Web refused the request (HTTP {}, code {})",
        status.as_u16(),
        envelope["code"]
    );
    Ok(envelope["data"].clone())
}

pub(super) async fn bind(mail: &Mailbox, checkout: &Path, peer: &Peer, port: u16) -> Result<()> {
    let home =
        kimi_code_root_in(&home_dir()?, std::env::var_os("KIMI_CODE_HOME")).canonicalize()?;
    let native = NativeSession::connect(&home, port, peer, checkout).await?;
    mail.bind_kimi_web(
        &peer.address,
        &KimiWebWake {
            port,
            server_id: native.server_id,
            home,
            owner: None,
        },
    )?;
    Ok(())
}

#[cfg(target_os = "linux")]
async fn discover(
    home: &Path,
    peer: &Peer,
    checkout: &Path,
    receiver: bool,
) -> Result<Option<KimiWebWake>> {
    let Some((instance, owner)) = owner::find(home, &peer.session, receiver) else {
        return Ok(None);
    };
    let native = NativeSession::connect(home, instance.port, peer, checkout).await?;
    Ok(Some(KimiWebWake {
        port: instance.port,
        server_id: native.server_id,
        home: home.to_path_buf(),
        owner: Some(owner),
    }))
}

/// Pin the native receiving process before its active writer lease is released
/// for the idle interval. Sender-side discovery requires a live writer.
#[cfg(target_os = "linux")]
pub(super) async fn observe_profile(project: &Path, harness: &str, payload: &Value) -> Result<()> {
    let home =
        kimi_code_root_in(&home_dir()?, std::env::var_os("KIMI_CODE_HOME")).canonicalize()?;
    let Some((mail, peer)) = super::peer::observed(project, harness, payload)? else {
        return Ok(());
    };
    if owner::foreign_hook(&home, &peer.session) {
        mail.clear_auto_kimi_web(&peer.address)?;
    } else if let Some(route) = discover(&home, &peer, project, true).await? {
        mail.bind_kimi_web(&peer.address, &route)?;
    }
    Ok(())
}

pub(super) async fn wake(mail: &Mailbox, msg: &Message) -> Result<Option<&'static str>> {
    let bound = mail.kimi_web_target(&msg.to)?;
    #[cfg(target_os = "linux")]
    let bound = match bound {
        Some((peer, route, checkout))
            if route.owner.as_ref().is_some_and(|owner| {
                !owner::matches(&route.home, &peer.session, route.port, owner)
            }) =>
        {
            let recovered = discover(&route.home, &peer, &checkout, false)
                .await?
                .context("Kimi Web native session owner is unavailable")?;
            Some((peer, recovered, checkout))
        }
        Some(bound) => Some(bound),
        None => {
            let Some((peer, checkout)) = mail.kimi_session_target(&msg.to)? else {
                return Ok(None);
            };
            let home = kimi_code_root_in(&home_dir()?, std::env::var_os("KIMI_CODE_HOME"));
            discover(&home, &peer, &checkout, false)
                .await?
                .map(|route| (peer, route, checkout))
        }
    };
    let Some((peer, route, checkout)) = bound else {
        return Ok(None);
    };
    let exchange = mail.thread(&msg.thread)?;
    let leg = match msg.kind {
        Kind::Question => exchange.question,
        Kind::Reply => exchange.reply.context("peer reply is missing")?,
    };
    if leg.presented {
        return Ok(Some("Already presented to the receiving session."));
    }
    if leg.native.is_some() {
        return Ok(Some(
            "Kimi Web already accepted a wake request for this message.",
        ));
    }
    let mut native = NativeSession::connect(&route.home, route.port, &peer, &checkout).await?;
    ensure!(
        native.server_id == route.server_id,
        "the Kimi Web server changed; rebind the exact session"
    );
    if let Some(expected) = &route.owner {
        #[cfg(target_os = "linux")]
        ensure!(
            owner::matches(&route.home, &peer.session, route.port, expected),
            "Kimi Web no longer owns this native session"
        );
        #[cfg(not(target_os = "linux"))]
        {
            let _ = expected;
            anyhow::bail!("Kimi Web native owner cannot be verified on this platform");
        }
    }
    native
        .session_url
        .path_segments_mut()
        .expect("HTTP has path segments")
        .push("prompts");
    let input = super::peer::native_input(msg);
    let prompt_id = format!("sr-peer-{}-{}", msg.thread.replace('@', "-"), msg.to);
    // The authenticated endpoint deduplicates this stable ID. If the
    // response is lost, recovery can retry the same submission.
    mail.record_receiver_attempt(msg)?;
    let receipt = data(
        native
            .client
            .post(native.session_url)
            .bearer_auth(native.token)
            .json(&json!({
                "prompt_id": prompt_id,
                "content": [{ "type": "text", "text": input }]
            })),
    )
    .await?;
    ensure!(
        receipt["prompt_id"] == prompt_id,
        "Kimi Web returned a different prompt receipt"
    );
    let status = match receipt["status"].as_str() {
        Some("running") => "Kimi Web started a turn in the addressed session.",
        Some("queued") => "Kimi Web accepted the wake prompt for the addressed session.",
        _ => anyhow::bail!("Kimi Web did not start or queue the wake prompt"),
    };
    mail.record_native(
        msg,
        "kimi-web",
        stateroot_core::peers::DeliveryMode::Followup,
        Some(&prompt_id),
    )?;
    Ok(Some(status))
}
