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

#[derive(Deserialize)]
struct Instance {
    host: String,
    port: u16,
    heartbeat_at: i64,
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
        let now = chrono::Utc::now().timestamp_millis();
        let running = fs::read_dir(home.join("server/instances"))
            .context("no Kimi Web server registry")?
            .filter_map(Result::ok)
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
            .filter_map(|entry| fs::read(entry.path()).ok())
            .filter_map(|bytes| serde_json::from_slice::<Instance>(&bytes).ok())
            .any(|entry| {
                entry.host == "127.0.0.1"
                    && entry.port == port
                    && (0..=60_000).contains(&now.saturating_sub(entry.heartbeat_at))
            });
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
        },
    )?;
    Ok(())
}

pub(super) async fn wake(mail: &Mailbox, msg: &Message) -> Result<Option<&'static str>> {
    let Some((peer, route, checkout)) = mail.kimi_web_target(&msg.to)? else {
        return Ok(None);
    };
    let exchange = mail.thread(&msg.thread)?;
    let presented = match msg.kind {
        Kind::Question => exchange.question.presented,
        Kind::Reply => exchange.reply.is_some_and(|delivery| delivery.presented),
    };
    if presented {
        return Ok(Some("Already presented to the receiving session."));
    }
    let mut native = NativeSession::connect(&route.home, route.port, &peer, &checkout).await?;
    ensure!(
        native.server_id == route.server_id,
        "the Kimi Web server changed; rebind the exact session"
    );
    native
        .session_url
        .path_segments_mut()
        .expect("HTTP has path segments")
        .push("prompts");
    let input = format!(
        "StateRoot has an addressed peer message for this session. Read the attached StateRoot peer notice. If it is missing, run stateroot peer inbox --as {}. Continue your existing work in this checkout.",
        peer.address
    );
    let prompt_id = format!("sr-peer-{}-{}", msg.thread.replace('@', "-"), msg.to);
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
    match receipt["status"].as_str() {
        Some("running") => Ok(Some("Kimi Web started a turn in the addressed session.")),
        Some("queued") => Ok(Some(
            "Kimi Web accepted the wake prompt for the addressed session.",
        )),
        _ => anyhow::bail!("Kimi Web did not start or queue the wake prompt"),
    }
}
