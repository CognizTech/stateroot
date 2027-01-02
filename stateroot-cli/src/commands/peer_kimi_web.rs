//! A bound peer can be woken by the Kimi Web server that hosts its session.
//! The server token is used only on a discovered loopback endpoint.

use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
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
    if let Err(error) = super::peer::recover_peer(mail, peer).await {
        tracing::debug!("Kimi Web peer recovery unavailable: {error:#}");
    }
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

async fn validated_native(
    route: &KimiWebWake,
    peer: &Peer,
    checkout: &Path,
) -> Result<NativeSession> {
    let native = NativeSession::connect(&route.home, route.port, peer, checkout).await?;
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
    Ok(native)
}

fn host_key(route: &KimiWebWake, peer: &Peer) -> String {
    match &route.owner {
        Some(owner) => format!(
            "{}:{}:{}:{}:{}:{}",
            route.server_id,
            route.port,
            owner.registry_id,
            owner.lease_digest,
            owner.receiver_bound,
            peer.session
        ),
        None => format!("{}:{}:direct:{}", route.server_id, route.port, peer.session),
    }
}

pub(super) async fn wake_batch(
    mail: &Mailbox,
    peer: &Peer,
    messages: &[Message],
) -> Result<Option<&'static str>> {
    let address = &peer.address;
    let bound = mail.kimi_web_target(address)?;
    #[cfg(target_os = "linux")]
    let bound = match bound {
        Some((bound_peer, route, checkout))
            if route.owner.as_ref().is_some_and(|owner| {
                !owner::matches(&route.home, &bound_peer.session, route.port, owner)
            }) =>
        {
            let recovered = discover(&route.home, &bound_peer, &checkout, false)
                .await?
                .context("Kimi Web native session owner is unavailable")?;
            Some((bound_peer, recovered, checkout))
        }
        Some(bound) => Some(bound),
        None => {
            let Some((bound_peer, checkout)) = mail.kimi_session_target(address)? else {
                return Ok(None);
            };
            let home = kimi_code_root_in(&home_dir()?, std::env::var_os("KIMI_CODE_HOME"));
            discover(&home, &bound_peer, &checkout, false)
                .await?
                .map(|route| (bound_peer, route, checkout))
        }
    };
    let Some((peer, route, checkout)) = bound else {
        return Ok(None);
    };
    let host = host_key(&route, &peer);
    let mut candidates = messages
        .iter()
        .filter(|msg| msg.to == peer.address)
        .cloned()
        .collect::<Vec<_>>();
    let mut retry_threads: Option<Vec<String>> = None;
    let mut live_claim = false;
    let mut blocked_threads: Vec<String> = Vec::new();
    let mut target_validated = false;
    for active in mail.activation_pending(&peer)? {
        if active.route != "kimi-web" {
            mail.update_activation(
                &peer,
                &active.batch,
                Some("released"),
                None,
                None,
                Some("native route changed"),
            )?;
            continue;
        }
        let host_changed = matches!(active.host.as_deref(), Some(old) if old != host.as_str());
        if host_changed {
            // The Kimi Web server or its owned writer changed. Any retained
            // old server-side prompt is gone with it; reset unpresented
            // native evidence so the stable prompt ID can be reconciled.
            if !target_validated {
                let _ = validated_native(&route, &peer, &checkout).await?;
                target_validated = true;
            }
            let mut unpresented = Vec::new();
            for thread in &active.threads {
                if let Some(delivery) = mail.delivery_by_thread(&peer, thread)? {
                    if delivery.message.to == peer.address && !delivery.presented {
                        unpresented.push(delivery.message);
                    }
                }
            }
            let mut guards = Vec::new();
            let mut claimed = false;
            for message in &unpresented {
                match mail.try_dispatch(message)? {
                    Some(guard) => guards.push(guard),
                    None => {
                        claimed = true;
                        break;
                    }
                }
            }
            if claimed {
                live_claim = true;
                continue;
            }
            for message in unpresented {
                mail.reset_unpresented_native_attempt(&message)?;
                if !candidates.iter().any(|msg| msg.thread == message.thread) {
                    candidates.push(message);
                }
            }
            mail.update_activation(
                &peer,
                &active.batch,
                Some("released"),
                None,
                None,
                Some("Kimi Web server or owner changed"),
            )?;
            drop(guards);
        } else if active.state == "requested"
            && active.host.as_deref() == Some(host.as_str())
            && retry_threads.is_none()
        {
            // A crash or retry left the prompt unconfirmed on this exact
            // host. Retry only that batch with its stable prompt ID; do not
            // admit new mail or replay a legacy ambiguous host identity.
            if !target_validated {
                let _ = validated_native(&route, &peer, &checkout).await?;
                target_validated = true;
            }
            let mut retry = Vec::new();
            for thread in &active.threads {
                if let Some(delivery) = mail.delivery_by_thread(&peer, thread)? {
                    if delivery.message.to == peer.address && !delivery.presented {
                        retry.push(delivery.message);
                    }
                }
            }
            let mut guards = Vec::new();
            let mut claimed = false;
            for message in &retry {
                match mail.try_dispatch(message)? {
                    Some(guard) => guards.push(guard),
                    None => {
                        claimed = true;
                        break;
                    }
                }
            }
            if claimed {
                live_claim = true;
                continue;
            }
            for message in &retry {
                mail.reset_unpresented_native_attempt(message)?;
            }
            mail.update_activation(
                &peer,
                &active.batch,
                Some("released"),
                None,
                None,
                Some("retrying requested Kimi Web batch with stable prompt ID"),
            )?;
            drop(guards);
            if !retry.is_empty() {
                retry_threads = Some(active.threads.clone());
                candidates = retry;
            }
        } else if active.host.is_none() {
            // Legacy records without host evidence are ambiguous. Never
            // resubmit their rows; keep the retained activation intact.
            for thread in &active.threads {
                if !blocked_threads.contains(thread) {
                    blocked_threads.push(thread.clone());
                }
            }
        }
    }
    if live_claim {
        return Ok(Some(super::peer::LIVE_RECEIVER));
    }
    super::peer::sort_pending_for_wake(&mut candidates);
    if retry_threads.is_none() {
        let accepted = mail.activation_pending(&peer)?.into_iter().any(|active| {
            active.route == "kimi-web"
                && active.state == "accepted"
                && active.host.as_deref() == Some(host.as_str())
        });
        if accepted {
            let pending_steer = candidates.iter().any(|msg| {
                msg.mode == stateroot_core::peers::DeliveryMode::Steer
                    && mail
                        .delivery(msg)
                        .is_ok_and(|delivery| !delivery.presented && delivery.native.is_none())
            });
            if !pending_steer {
                return Ok(Some(super::peer::COALESCED_WAKE));
            }
            candidates.retain(|msg| msg.mode == stateroot_core::peers::DeliveryMode::Steer);
        }
    }
    if retry_threads.is_none()
        && candidates.iter().any(|msg| {
            msg.mode == stateroot_core::peers::DeliveryMode::Steer
                && mail
                    .delivery(msg)
                    .is_ok_and(|delivery| !delivery.presented && delivery.native.is_none())
        })
    {
        candidates.retain(|msg| msg.mode == stateroot_core::peers::DeliveryMode::Steer);
    }
    let mut eligible = Vec::new();
    let mut saw_presented = false;
    let mut saw_accepted = false;
    let mut saw_uncertain = false;
    for msg in &candidates {
        if msg.to != peer.address {
            continue;
        }
        let exchange = mail.thread(&msg.thread)?;
        let leg = match msg.kind {
            Kind::Question => exchange.question,
            Kind::Reply => exchange.reply.context("peer reply is missing")?,
        };
        let delivery = mail.delivery(msg)?;
        if blocked_threads.iter().any(|thread| thread == &msg.thread) {
            saw_uncertain = true;
            continue;
        }
        if leg.presented || delivery.presented {
            saw_presented = true;
            continue;
        }
        if leg.native.is_some() || delivery.native.is_some() {
            saw_accepted = true;
            continue;
        }
        if delivery.state != "queued" {
            saw_uncertain = true;
            continue;
        }
        eligible.push(leg.message);
    }
    eligible.truncate(stateroot_core::peers::MAX_BATCH_MESSAGES);
    if eligible.is_empty() {
        return Ok(Some(if saw_presented {
            "Already presented to the receiving session."
        } else if saw_accepted {
            "Kimi Web already accepted a wake request for this message."
        } else if saw_uncertain {
            "A prior Kimi Web wake request has an uncertain outcome. The message is retained."
        } else if retry_threads.is_some() {
            super::peer::COALESCED_WAKE
        } else {
            "No eligible Kimi Web delivery."
        }));
    }
    let mut native = validated_native(&route, &peer, &checkout).await?;
    let mut _dispatch_guards = Vec::new();
    let mut live_receiver = false;
    let mut retained = Vec::new();
    for msg in eligible {
        let still_queued = mail.delivery(&msg).is_ok_and(|delivery| {
            !delivery.presented && delivery.native.is_none() && delivery.state == "queued"
        });
        if !still_queued {
            continue;
        }
        match mail.try_dispatch(&msg)? {
            Some(guard) => {
                retained.push(msg);
                _dispatch_guards.push(guard);
            }
            None => live_receiver = true,
        }
    }
    eligible = retained;
    if eligible.is_empty() {
        return Ok(Some(if live_receiver {
            super::peer::LIVE_RECEIVER
        } else {
            "No eligible Kimi Web delivery."
        }));
    }
    native
        .session_url
        .path_segments_mut()
        .expect("HTTP has path segments")
        .push("prompts");
    let input = super::peer::native_input_batch(&eligible);
    let prompt_id = if eligible.len() == 1 {
        format!(
            "sr-peer-{}-{}",
            eligible[0].thread.replace('@', "-"),
            peer.address
        )
    } else {
        let mut hasher = Sha256::new();
        for msg in &eligible {
            hasher.update(msg.thread.as_bytes());
            hasher.update(b"\n");
        }
        hasher.update(peer.address.as_bytes());
        let digest = format!("{:x}", hasher.finalize());
        format!("sr-peer-batch-{}-{}", &digest[..16], peer.address)
    };
    // The authenticated endpoint deduplicates this stable ID. If the
    // response is lost, recovery can retry the same submission.
    let batch = uuid::Uuid::now_v7().to_string();
    for msg in &eligible {
        mail.record_receiver_attempt(msg)?;
    }
    mail.record_activation_messages(
        &peer,
        &batch,
        "kimi-web",
        &eligible,
        "requested",
        Some(&host),
        None,
    )?;
    let receipt = match data(
        native
            .client
            .post(native.session_url)
            .bearer_auth(native.token)
            .json(&json!({
                "prompt_id": prompt_id,
                "content": [{ "type": "text", "text": input }]
            })),
    )
    .await
    {
        Ok(receipt) => receipt,
        Err(error) => {
            mail.update_activation(
                &peer,
                &batch,
                Some("failed"),
                None,
                None,
                Some("kimi web submission failed"),
            )?;
            return Err(error);
        }
    };
    if receipt["prompt_id"] != prompt_id {
        mail.update_activation(
            &peer,
            &batch,
            Some("failed"),
            None,
            None,
            Some("kimi web receipt mismatch"),
        )?;
        anyhow::bail!("Kimi Web returned a different prompt receipt");
    }
    let status = match receipt["status"].as_str() {
        Some("running") => "Kimi Web started a turn in the addressed session.",
        Some("queued") => "Kimi Web accepted the wake prompt for the addressed session.",
        _ => {
            mail.update_activation(
                &peer,
                &batch,
                Some("failed"),
                None,
                None,
                Some("kimi web status unconfirmed"),
            )?;
            anyhow::bail!("Kimi Web did not start or queue the wake prompt");
        }
    };
    for msg in &eligible {
        mail.record_native(
            msg,
            "kimi-web",
            stateroot_core::peers::DeliveryMode::Followup,
            Some(&prompt_id),
        )?;
    }
    mail.update_activation(
        &peer,
        &batch,
        Some("accepted"),
        Some(&prompt_id),
        None,
        None,
    )?;
    Ok(Some(status))
}
