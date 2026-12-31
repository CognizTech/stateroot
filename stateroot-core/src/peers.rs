//! Addressed questions between existing sessions. Each immutable message has
//! one recipient and lives in that mailbox. Presentation moves the same file.
//! The question ID carries its original destination so status and reply lookups
//! never scan conversations or depend on a machine-local absolute path.

use crate::{harness_identity, local_store, path_identity, roots, safe_io, todo_federation};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Peer {
    pub address: String,
    pub harness: String,
    pub session: String,
    pub fork: Option<String>,
    pub registered_at: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Question,
    Reply,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeliveryMode {
    #[default]
    Followup,
    Steer,
}

impl std::fmt::Display for DeliveryMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Followup => "followup",
            Self::Steer => "steer",
        })
    }
}

impl std::str::FromStr for DeliveryMode {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "followup" => Ok(Self::Followup),
            "steer" => Ok(Self::Steer),
            _ => Err("choose followup or steer"),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PeerProject {
    pub id: String,
    pub name: String,
    pub sender: Peer,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Relation {
    Followup,
    Correction,
    Retry,
    Duplicate,
    Return,
}

impl std::fmt::Display for Relation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Followup => "followup",
            Self::Correction => "correction",
            Self::Retry => "retry",
            Self::Duplicate => "duplicate",
            Self::Return => "return",
        })
    }
}

impl std::str::FromStr for Relation {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "followup" => Ok(Self::Followup),
            "correction" => Ok(Self::Correction),
            "retry" => Ok(Self::Retry),
            "duplicate" => Ok(Self::Duplicate),
            "return" => Ok(Self::Return),
            _ => Err("choose followup, correction, retry, duplicate or return"),
        }
    }
}

/// Explicit binding from a later message to the exchange it amends. Source
/// pointers (root, plan, fork, sender) stay on the message itself.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Links {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub responds_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relation: Option<Relation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_launch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_attempt: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork: Option<String>,
}

impl Links {
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// Caller-supplied relationship declaration for one new send.
#[derive(Clone, Debug, Default)]
pub struct LinkInput {
    pub relation: Option<Relation>,
    pub responds_to: Option<String>,
    pub worker_launch: Option<String>,
    pub worker_attempt: Option<u64>,
    pub delegation: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Message {
    pub thread: String,
    pub kind: Kind,
    pub from: Peer,
    pub to: String,
    pub sent_at: String,
    pub root: Option<String>,
    pub plan: Option<String>,
    pub text: String,
    #[serde(default)]
    pub mode: DeliveryMode,
    // The existing question envelope stays readable by earlier clients.
    #[serde(default)]
    pub one_way: bool,
    /// New addressed requests authorize cold delivery after a verified exit.
    /// Legacy retained mail and internal delegation notices stay passive.
    #[serde(default, skip_serializing_if = "is_false")]
    pub reopen_on_delivery: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_project: Option<PeerProject>,
    /// Optional explicit relation to an earlier exchange. Older mail omits it;
    /// replies derive their return link from thread and kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub links: Option<Links>,
    /// A lookup pointer only. Authority lives outside both mailboxes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_id: Option<String>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl Message {
    pub fn is_delegation_notice(&self) -> bool {
        self.one_way
            && self.from.harness == "stateroot"
            && self.from.session == "delegation"
            && self.work_id.is_none()
    }

    /// Declared relationships, or the return link inherent in a legacy reply.
    /// Old questions are never given invented relationships.
    pub fn effective_links(&self) -> Option<Links> {
        if self.links.is_some() {
            return self.links.clone();
        }
        if self.kind == Kind::Reply {
            return Some(Links {
                responds_to: Some(self.thread.clone()),
                relation: Some(Relation::Return),
                request: self
                    .thread
                    .split_once('@')
                    .map(|(request, _)| request.to_owned()),
                plan: self.plan.clone(),
                fork: self.from.fork.clone(),
                ..Links::default()
            });
        }
        None
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct NativeReceipt {
    pub route: String,
    pub effective_mode: Option<DeliveryMode>,
    pub native_id: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Delivery {
    pub message: Message,
    pub presented: bool,
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wake_detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeReceipt>,
}

#[derive(Debug, Serialize)]
pub struct Thread {
    pub question: Delivery,
    pub reply: Option<Delivery>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KimiWebWake {
    pub port: u16,
    pub server_id: String,
    pub home: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<KimiWebOwner>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct KimiWebOwner {
    pub registry_id: String,
    pub lease_digest: String,
    #[serde(default)]
    pub receiver_bound: bool,
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))[..32].to_owned()
}

fn valid_address(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn question_recipient(thread: &str) -> io::Result<&str> {
    thread
        .split_once('@')
        .and_then(|(id, to)| (valid_address(id) && valid_address(to)).then_some(to))
        .ok_or_else(|| io::Error::other("invalid peer question ID"))
}

fn invalid_link_id(value: &str) -> bool {
    value.is_empty() || value.len() > 256 || value.chars().any(char::is_control)
}

fn invalid_links(links: &Links, thread: &str, kind: Kind) -> bool {
    let bad_target = links.responds_to.as_deref().is_some_and(|target| {
        question_recipient(target).is_err() || (kind == Kind::Question && target == thread)
    });
    let bad_relation = match kind {
        Kind::Reply => {
            links
                .relation
                .is_some_and(|relation| relation != Relation::Return)
                || links
                    .responds_to
                    .as_deref()
                    .is_some_and(|target| target != thread)
        }
        Kind::Question => links.relation == Some(Relation::Return),
    };
    let bad_request = links
        .request
        .as_deref()
        .is_some_and(|request| !valid_address(request));
    let bad_worker = links.worker_launch.is_some() != links.worker_attempt.is_some()
        || links.worker_attempt == Some(0)
        || links
            .worker_launch
            .as_deref()
            .is_some_and(|launch| Uuid::parse_str(launch).is_err());
    let bad_fields = [&links.delegation, &links.plan, &links.fork]
        .into_iter()
        .flatten()
        .any(|value| invalid_link_id(value));
    bad_target || bad_relation || bad_request || bad_worker || bad_fields
}

fn read<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(io::Error::other),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub struct Mailbox {
    project: PathBuf,
    directory: PathBuf,
    project_id: String,
    project_name: String,
    fork: Option<String>,
}

impl Mailbox {
    pub fn open(project: &Path) -> io::Result<Self> {
        let manifest = local_store::read_manifest(project)
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("peer messaging requires an initialized project"))?;
        let project_id = manifest["project_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| io::Error::other("missing project identity"))?
            .to_owned();
        let owner = roots::retained_storage_owner(project).map_err(io::Error::other)?;
        let fork = local_store::fork_context(project).map(|ctx| ctx.fork);
        if fork.is_none() && !path_identity::same_directory(project, &owner)? {
            return Err(io::Error::other(
                "peer messaging requires the trunk or a registered fork checkout",
            ));
        }
        let directory = local_store::root(&owner)
            .join("local/peers-v1")
            .join(digest(project_id.as_bytes()));
        Ok(Self {
            project: project.to_owned(),
            directory,
            project_id,
            project_name: manifest["name"].as_str().unwrap_or_default().to_owned(),
            fork,
        })
    }

    pub fn project_id(&self) -> &str {
        &self.project_id
    }

    /// A launch belongs to the whole local project, including registered
    /// worktrees. It is separate from the per-session mailbox directories.
    pub fn launch_path(&self, id: Uuid) -> PathBuf {
        self.directory.join("launches").join(format!("{id}.json"))
    }

    /// A fresh ID per delegation attempt, shared across this project's worktrees.
    pub fn worker_path(&self, launch: Uuid) -> PathBuf {
        self.directory
            .join("workers")
            .join(format!("{launch}.json"))
    }

    fn address(&self, harness: &str, session: &str, fork: Option<&str>) -> String {
        Self::project_address(&self.project_id, harness, session, fork)
    }

    fn project_address(project: &str, harness: &str, session: &str, fork: Option<&str>) -> String {
        let identity = serde_json::to_vec(&(project, fork, harness, session))
            .expect("string tuple serializes");
        digest(&identity)
    }

    fn directory_for(&self, address: &str) -> io::Result<PathBuf> {
        if !valid_address(address) {
            return Err(io::Error::other("invalid peer address; use peer list"));
        }
        Ok(self.directory.join(address))
    }

    pub fn pending_dir(&self, peer: &Peer) -> io::Result<PathBuf> {
        Ok(self.directory_for(&peer.address)?.join("pending"))
    }

    /// Overlapping hook processes may offer mail to the same session. Only
    /// serialize presentation when there is mail; senders can still enqueue.
    pub fn offer(
        &self,
        peer: &Peer,
        mode: Option<DeliveryMode>,
    ) -> io::Result<Option<(safe_io::ResourceMutationGuard, Message)>> {
        self.offer_where(peer, mode, |_| true)
    }

    pub fn offer_where(
        &self,
        peer: &Peer,
        mode: Option<DeliveryMode>,
        include: impl Fn(&Message) -> bool,
    ) -> io::Result<Option<(safe_io::ResourceMutationGuard, Message)>> {
        for message in self.inbox(peer, usize::MAX)? {
            if !include(&message) || mode.is_some_and(|wanted| message.mode != wanted) {
                continue;
            }
            if let Some(offer) = self.claim(peer, mode, &message.thread, false)? {
                return Ok(Some(offer));
            }
        }
        Ok(None)
    }

    pub fn offer_thread(
        &self,
        peer: &Peer,
        mode: Option<DeliveryMode>,
        thread: &str,
    ) -> io::Result<Option<(safe_io::ResourceMutationGuard, Message)>> {
        self.claim(peer, mode, thread, true)
    }

    fn claim(
        &self,
        peer: &Peer,
        mode: Option<DeliveryMode>,
        thread: &str,
        reconcile: bool,
    ) -> io::Result<Option<(safe_io::ResourceMutationGuard, Message)>> {
        question_recipient(thread)?;
        let dir = self.directory_for(&peer.address)?;
        if !dir
            .join("pending")
            .join(format!("{thread}.json"))
            .try_exists()?
        {
            return Ok(None);
        }
        let Some(guard) =
            safe_io::ResourceMutationGuard::acquire(dir.join(format!("presentation-{thread}")))?
        else {
            return Ok(None);
        };
        Ok(self
            .lookup(&peer.address, thread)?
            .filter(|leg| {
                !leg.presented
                    && (reconcile || leg.state == "queued")
                    && mode.is_none_or(|m| m == leg.message.mode)
            })
            .map(|leg| (guard, leg.message)))
    }

    fn registration(&self, address: &str) -> io::Result<Option<Peer>> {
        let path = self.directory_for(address)?.join("peer.json");
        let peer: Option<Peer> = read(&path)?;
        if let Some(p) = &peer {
            if p.address != address
                || self.address(&p.harness, &p.session, p.fork.as_deref()) != address
            {
                return Err(io::Error::other("peer registration identity mismatch"));
            }
        }
        Ok(peer)
    }

    pub fn join(&self, harness: &str, session: &str) -> io::Result<Peer> {
        if harness.trim().is_empty() || session.trim().is_empty() || session == "unknown" {
            return Err(io::Error::other(
                "a harness and exact session ID are required",
            ));
        }
        let harness = harness_identity::normalize(harness);
        let address = self.address(&harness, session, self.fork.as_deref());
        if let Some(existing) = self.registration(&address)? {
            return Ok(existing);
        }
        let dir = self.directory_for(&address)?;
        fs::create_dir_all(dir.join("pending"))?;
        fs::create_dir_all(dir.join("presented"))?;
        let _guard =
            safe_io::ResourceLock::acquire(dir.join("mail.lock")).map_err(io::Error::other)?;
        if let Some(existing) = self.registration(&address)? {
            return Ok(existing);
        }
        let peer = Peer {
            address,
            harness,
            session: session.into(),
            fork: self.fork.clone(),
            registered_at: local_store::now_rfc3339(),
        };
        safe_io::atomic_replace_json(&dir.join("peer.json"), &serde_json::to_value(&peer)?)?;
        Ok(peer)
    }

    pub fn registrations(&self) -> io::Result<Vec<io::Result<Peer>>> {
        self.registrations_up_to(usize::MAX).map(|(peers, _)| peers)
    }

    /// Read at most `limit` project-local registry entries. The flag reports
    /// that more entries remain, including when the bound fell on a non-peer.
    pub fn registrations_up_to(&self, limit: usize) -> io::Result<(Vec<io::Result<Peer>>, bool)> {
        let dirs = match fs::read_dir(&self.directory) {
            Ok(dirs) => dirs,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((Vec::new(), false)),
            Err(e) => return Err(e),
        };
        let mut peers = Vec::new();
        for (index, dir) in dirs.enumerate() {
            if index == limit {
                return Ok((peers, true));
            }
            let name = match dir {
                Ok(dir) => dir.file_name(),
                Err(err) => {
                    peers.push(Err(err));
                    continue;
                }
            };
            if let Some(address) = name.to_str().filter(|s| valid_address(s)) {
                if let Some(peer) = self.registration(address).transpose() {
                    peers.push(peer);
                }
            }
        }
        Ok((peers, false))
    }

    pub fn peers(&self) -> io::Result<Vec<Peer>> {
        let mut peers = self
            .registrations()?
            .into_iter()
            .collect::<io::Result<Vec<_>>>()?;
        peers.sort_by(|a, b| {
            (&a.fork, &a.harness, &a.session).cmp(&(&b.fork, &b.harness, &b.session))
        });
        Ok(peers)
    }

    pub fn own(&self, address: &str, actor: Option<&str>) -> io::Result<Peer> {
        let peer = self
            .registration(address)?
            .ok_or_else(|| io::Error::other("unknown peer in this project"))?;
        if let Some(actor) =
            actor.filter(|actor| harness_identity::normalize(actor) != peer.harness)
        {
            return Err(io::Error::other(format!(
                "Peer {address} belongs to {}, but the caller is {actor}. Use your own {actor} session identity.",
                peer.harness
            )));
        }
        if self.fork != peer.fork {
            let checkout = self.checkout(&peer).map_or_else(
                |_| "the receiving worktree is unavailable".into(),
                |path| format!("use working directory {}", path.display()),
            );
            return Err(io::Error::other(format!(
                "Peer {address} belongs to {} on {}, but this checkout is {}. For this address, {checkout}.",
                peer.harness, peer.fork.as_deref().unwrap_or("trunk"), self.fork.as_deref().unwrap_or("trunk")
            )));
        }
        Ok(peer)
    }

    /// Resolve an exact native session already observed in this checkout.
    pub fn session_peer(&self, harness: &str, session: &str) -> io::Result<Option<Peer>> {
        let harness = harness_identity::normalize(harness);
        self.registration(&self.address(&harness, session, self.fork.as_deref()))
    }

    pub fn bind_kimi_web(&self, address: &str, route: &KimiWebWake) -> io::Result<()> {
        let peer = self.own(address, Some("kimi"))?;
        let directory = self.directory_for(&peer.address)?;
        let _guard = safe_io::ResourceLock::acquire(directory.join("kimi-web.lock"))
            .map_err(io::Error::other)?;
        let path = directory.join("kimi-web.json");
        if route.owner.is_some()
            && read::<KimiWebWake>(&path)?.is_some_and(|old| old.owner.is_none())
        {
            return Ok(());
        }
        safe_io::atomic_replace_json(&path, &serde_json::to_value(route)?)
    }

    pub fn clear_auto_kimi_web(&self, address: &str) -> io::Result<()> {
        let peer = self.own(address, Some("kimi"))?;
        let directory = self.directory_for(&peer.address)?;
        let _guard = safe_io::ResourceLock::acquire(directory.join("kimi-web.lock"))
            .map_err(io::Error::other)?;
        let path = directory.join("kimi-web.json");
        if read::<KimiWebWake>(&path)?.is_some_and(|route| route.owner.is_some()) {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    pub fn kimi_web_target(
        &self,
        address: &str,
    ) -> io::Result<Option<(Peer, KimiWebWake, PathBuf)>> {
        let Some(route) = read(&self.directory_for(address)?.join("kimi-web.json"))? else {
            return Ok(None);
        };
        let (peer, checkout) = self.wake_target(address, "kimi")?;
        Ok(Some((peer, route, checkout)))
    }

    pub fn kimi_session_target(&self, address: &str) -> io::Result<Option<(Peer, PathBuf)>> {
        self.session_target(address, "kimi")
    }

    pub fn session_target(
        &self,
        address: &str,
        harness: &str,
    ) -> io::Result<Option<(Peer, PathBuf)>> {
        let Some(peer) = self.registration(address)?.filter(|p| p.harness == harness) else {
            return Ok(None);
        };
        let checkout = self.checkout(&peer)?;
        Ok(Some((peer, checkout)))
    }

    pub fn bind_codex_socket(&self, address: &str, socket: &Path) -> io::Result<bool> {
        let peer = self.own(address, Some("codex"))?;
        let path = self.directory_for(&peer.address)?.join("codex-socket.json");
        if read::<PathBuf>(&path)?.as_deref() == Some(socket) {
            return Ok(false);
        }
        safe_io::atomic_replace_json(&path, &serde_json::to_value(socket)?)?;
        Ok(true)
    }

    pub fn codex_target(&self, address: &str) -> io::Result<Option<(Peer, PathBuf, PathBuf)>> {
        let Some(socket) = read(&self.directory_for(address)?.join("codex-socket.json"))? else {
            return Ok(None);
        };
        let (peer, checkout) = self.wake_target(address, "codex")?;
        Ok(Some((peer, socket, checkout)))
    }

    fn wake_target(&self, address: &str, harness: &str) -> io::Result<(Peer, PathBuf)> {
        self.session_target(address, harness)?
            .ok_or_else(|| io::Error::other("wake binding has no matching peer"))
    }

    pub fn checkout(&self, peer: &Peer) -> io::Result<PathBuf> {
        let owner = roots::retained_storage_owner(&self.project).map_err(io::Error::other)?;
        match &peer.fork {
            Some(fork) => roots::registered_worktree_path(&owner, fork)
                .ok_or_else(|| io::Error::other("The receiving worktree is unavailable")),
            None => Ok(owner),
        }
    }

    pub fn resolve_recipient(&self, selector: &str) -> io::Result<Peer> {
        if valid_address(selector) {
            return self
                .registration(selector)?
                .ok_or_else(|| io::Error::other("unknown recipient in this project"));
        }
        let (kind, value) = selector
            .split_once(':')
            .filter(|(kind, value)| matches!(*kind, "fork" | "plan" | "trunk") && !value.is_empty())
            .ok_or_else(|| {
                io::Error::other("use a peer address, fork:<name>, trunk:<harness>, or plan:<id>")
            })?;
        let mut found = None;
        for peer in self.peers()? {
            let matches = match kind {
                "fork" => peer.fork.as_deref() == Some(value),
                "trunk" => {
                    peer.fork.is_none() && peer.harness == harness_identity::normalize(value)
                }
                _ => {
                    let id = crate::harness_install::registry::quirk_any(&peer.harness)
                        .map_or(peer.harness.as_str(), |q| q.id);
                    self.checkout(&peer)
                        .ok()
                        .and_then(|dir| todo_federation::bound_plan_id(&dir, id, &peer.session))
                        .as_deref()
                        == Some(value)
                }
            };
            if matches && found.replace(peer).is_some() {
                return Err(io::Error::other(
                    "multiple registered sessions match; use the exact address from peer list",
                ));
            }
        }
        found.ok_or_else(|| io::Error::other("no registered session matches; inspect peer list. A plan assignment alone does not identify a conversation. For delegated work inspect delegate status <id> --json and use delegate:<exact-id>. Never guess a recipient."))
    }

    /// Pin a symbolic recipient before enqueue so retrying the same operation
    /// after a reassignment cannot silently reroute the original message.
    pub fn resolve_request(
        &self,
        sender: &Peer,
        request: Uuid,
        selector: &str,
    ) -> io::Result<String> {
        self.resolve_request_with(sender, request, selector, || {
            self.resolve_recipient(selector)
        })
    }

    /// Resolve only on first send. A retry must never follow a reassigned worker.
    pub fn resolve_request_with(
        &self,
        sender: &Peer,
        request: Uuid,
        selector: &str,
        resolve: impl FnOnce() -> io::Result<Peer>,
    ) -> io::Result<String> {
        if valid_address(selector) {
            return Ok(selector.to_owned());
        }
        let dir = self.directory_for(&sender.address)?.join("outgoing");
        let path = dir.join(format!(
            "{}-{}.json",
            request.simple(),
            digest(selector.as_bytes())
        ));
        let _guard = safe_io::ResourceLock::acquire(path.with_extension("lock"))
            .map_err(io::Error::other)?;
        if let Some(address) = read::<String>(&path)? {
            return Ok(address);
        }
        let address = resolve()?.address;
        safe_io::atomic_replace_json(&path, &serde_json::to_value(&address)?)?;
        Ok(address)
    }

    pub fn record_native(
        &self,
        msg: &Message,
        route: &str,
        mode: DeliveryMode,
        native_id: Option<&str>,
    ) -> io::Result<()> {
        question_recipient(&msg.thread)?;
        let path = self
            .directory_for(&msg.to)?
            .join(format!("native-{}.json", msg.thread));
        safe_io::atomic_replace_json(
            &path,
            &serde_json::to_value(NativeReceipt {
                route: route.to_owned(),
                effective_mode: Some(mode),
                native_id: native_id.map(str::to_owned),
            })?,
        )
    }

    pub fn record_wake_detail(&self, msg: &Message, detail: &str) -> io::Result<()> {
        question_recipient(&msg.thread)?;
        let path = self
            .directory_for(&msg.to)?
            .join(format!("wake-detail-{}.json", msg.thread));
        if read::<String>(&path)?.as_deref() != Some(detail) {
            safe_io::atomic_replace_json(&path, &serde_json::Value::from(detail))?;
        }
        Ok(())
    }

    /// Called under the offer's kernel lock before a receiver invokes a
    /// non-idempotent native API. Only host readback settles this attempt.
    pub fn record_receiver_attempt(&self, msg: &Message) -> io::Result<()> {
        question_recipient(&msg.thread)?;
        let path = self
            .directory_for(&msg.to)?
            .join(format!("receiver-issued-{}.json", msg.thread));
        if !path.try_exists()? {
            safe_io::atomic_replace_json(&path, &serde_json::Value::from(true))?;
        }
        Ok(())
    }

    pub fn try_dispatch(
        &self,
        msg: &Message,
    ) -> io::Result<Option<safe_io::ResourceMutationGuard>> {
        question_recipient(&msg.thread)?;
        safe_io::ResourceMutationGuard::acquire(
            self.directory_for(&msg.to)?
                .join(format!("presentation-{}", msg.thread)),
        )
    }

    /// Serialize turn starts independently of the receiving hook. Retain an
    /// attempt before submitting to a native API without a retry guarantee.
    pub fn codex_wake_paths(&self, msg: &Message) -> io::Result<(PathBuf, PathBuf)> {
        question_recipient(&msg.thread)?;
        let dir = self.directory_for(&msg.to)?;
        Ok((
            dir.join("codex-wake"),
            dir.join(format!("codex-wake-{}.json", msg.thread)),
        ))
    }

    fn lookup(&self, recipient: &str, thread: &str) -> io::Result<Option<Delivery>> {
        let target = question_recipient(thread)?;
        let dir = self.directory_for(recipient)?;
        for (folder, presented) in [("pending", false), ("presented", true)] {
            if let Some(message) =
                read::<Message>(&dir.join(folder).join(format!("{thread}.json")))?
            {
                let origin = message.from_project.as_ref();
                if message.thread != thread
                    || message.to != recipient
                    || message.from.address == recipient
                    || origin.is_some_and(|project| {
                        project.id.is_empty()
                            || project.id == self.project_id
                            || !message.one_way
                            || message.kind != Kind::Question
                            || message.from.harness != "stateroot"
                            || message.from.session
                                != format!("project-notice-{}", project.sender.address)
                            || Self::project_address(
                                &project.id,
                                &project.sender.harness,
                                &project.sender.session,
                                project.sender.fork.as_deref(),
                            ) != project.sender.address
                    })
                    || self.address(
                        &message.from.harness,
                        &message.from.session,
                        message.from.fork.as_deref(),
                    ) != message.from.address
                    || message.work_id.as_ref().is_some_and(|id| {
                        !message.one_way
                            || message.kind != Kind::Question
                            || message.from.harness != "stateroot"
                            || (origin.is_none() && message.from.session != "delegation")
                            || id.len() != 64
                            || !id.bytes().all(|b| b.is_ascii_hexdigit())
                    })
                    || message
                        .links
                        .as_ref()
                        .is_some_and(|links| invalid_links(links, &message.thread, message.kind))
                    || match message.kind {
                        Kind::Question => target != recipient,
                        Kind::Reply => target != message.from.address,
                    }
                {
                    return Err(io::Error::other("peer message identity mismatch"));
                }
                let mut native: Option<NativeReceipt> =
                    read(&dir.join(format!("native-{thread}.json")))?;
                let mut state = if native.is_some() {
                    "accepted"
                } else {
                    "queued"
                };
                // Older Codex adapters kept their write-ahead record and
                // native receipt together. Preserve both confirmed and
                // indeterminate outcomes when inspecting an old exchange.
                if native.is_none() {
                    if let Some(prior) =
                        read::<serde_json::Value>(&dir.join(format!("codex-wake-{thread}.json")))?
                    {
                        state = "uncertain";
                        if let Some(id) = prior["submission"].as_str().or(prior["turn"].as_str()) {
                            native = Some(NativeReceipt {
                                route: "codex".into(),
                                effective_mode: prior["submission"]
                                    .as_str()
                                    .map(|_| DeliveryMode::Followup),
                                native_id: Some(id.into()),
                            });
                            state = "accepted";
                        }
                    }
                }
                if presented {
                    state = "presented";
                } else if state == "queued"
                    && dir
                        .join(format!("receiver-issued-{thread}.json"))
                        .try_exists()?
                {
                    state = "uncertain";
                }
                let wake_detail = if matches!(state, "queued" | "uncertain") {
                    read(&dir.join(format!("wake-detail-{thread}.json")))?
                } else {
                    None
                };
                return Ok(Some(Delivery {
                    message,
                    presented,
                    state,
                    wake_detail,
                    native,
                }));
            }
        }
        Ok(None)
    }

    /// Validate and materialize a relationship against the original exchange.
    /// The original prompt, result and receipts are never modified.
    fn resolve_links(
        &self,
        from: &Peer,
        to: &str,
        kind: Kind,
        input: LinkInput,
        own_plan: Option<&str>,
    ) -> io::Result<Links> {
        if input.worker_launch.is_some() != input.worker_attempt.is_some() {
            return Err(io::Error::other(
                "worker launch and attempt must be supplied together",
            ));
        }
        if input.worker_attempt == Some(0) {
            return Err(io::Error::other("worker attempt must be at least 1"));
        }
        let worker_launch = match input.worker_launch {
            Some(launch) => Some(
                Uuid::parse_str(&launch)
                    .map_err(|_| io::Error::other("worker launch must be a UUID"))?
                    .to_string(),
            ),
            None => None,
        };
        if [
            &input.delegation,
            &input.relation.as_ref().map(|r| r.to_string()),
        ]
        .into_iter()
        .flatten()
        .any(|value| {
            value.is_empty()
                || value.len() > 160
                || !value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        }) {
            return Err(io::Error::other(
                "delegation and relation identifiers contain unsupported characters",
            ));
        }
        if input.relation == Some(Relation::Return) && kind != Kind::Reply {
            return Err(io::Error::other(
                "use peer reply for a return; ask/notify relations are followup, correction, retry or duplicate",
            ));
        }
        let Some(target) = input.responds_to else {
            if input.relation.is_some() {
                return Err(io::Error::other(
                    "a relationship needs --relates-to with the original exchange ID",
                ));
            }
            if worker_launch.is_none() && input.delegation.is_none() {
                return Ok(Links::default());
            }
            return Ok(Links {
                worker_launch,
                worker_attempt: input.worker_attempt,
                delegation: input.delegation,
                plan: own_plan.map(str::to_owned),
                fork: from.fork.clone(),
                ..Links::default()
            });
        };
        question_recipient(&target)?;
        let exchange = self.thread(&target).map_err(|_| {
            io::Error::other("the referenced exchange does not exist in this project")
        })?;
        let original = &exchange.question.message;
        if !((from.address == original.from.address && to == original.to)
            || (from.address == original.to && to == original.from.address))
        {
            return Err(io::Error::other(
                "linked exchanges must have the original two participants",
            ));
        }
        let relation = match kind {
            Kind::Reply => {
                if from.address != original.to {
                    return Err(io::Error::other(
                        "only the addressed peer can reply in this exchange",
                    ));
                }
                if input.relation.is_some_and(|r| r != Relation::Return) {
                    return Err(io::Error::other(
                        "a reply always returns to its original exchange",
                    ));
                }
                Relation::Return
            }
            Kind::Question => input.relation.unwrap_or(Relation::Followup),
        };
        let original_links = original.effective_links();
        let request = target
            .split_once('@')
            .map(|(request, _)| request.to_owned());
        let inherited_plan = original_links
            .as_ref()
            .and_then(|links| links.plan.clone())
            .or_else(|| original.plan.clone());
        let inherited_fork = original
            .from
            .fork
            .clone()
            .or_else(|| original_links.as_ref().and_then(|links| links.fork.clone()));
        let inherited_worker = original_links.as_ref().and_then(|links| {
            links
                .worker_launch
                .clone()
                .zip(links.worker_attempt)
                .map(|(launch, attempt)| (launch, attempt, links.delegation.clone()))
        });
        let (worker_launch, worker_attempt, delegation) =
            match (worker_launch, input.worker_attempt) {
                (Some(launch), Some(attempt)) => (Some(launch), Some(attempt), input.delegation),
                _ => match inherited_worker {
                    Some((launch, attempt, inherited_delegation)) => (
                        Some(launch),
                        Some(attempt),
                        input.delegation.or(inherited_delegation),
                    ),
                    None => (
                        None,
                        None,
                        input
                            .delegation
                            .or_else(|| original_links.as_ref().and_then(|l| l.delegation.clone())),
                    ),
                },
            };
        Ok(Links {
            responds_to: Some(target),
            relation: Some(relation),
            request,
            worker_launch,
            worker_attempt,
            delegation,
            // A linked message keeps the original declared plan and fork;
            // the sender's current binding remains on Message.plan.
            plan: inherited_plan.or_else(|| own_plan.map(str::to_owned)),
            fork: inherited_fork.or_else(|| from.fork.clone()),
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn send(
        &self,
        from: Peer,
        to: &str,
        thread: &str,
        kind: Kind,
        text: &str,
        mode: DeliveryMode,
        one_way: bool,
        from_project: Option<PeerProject>,
        link_input: Option<LinkInput>,
        work_id: Option<&str>,
    ) -> io::Result<Message> {
        if text.trim().is_empty() || from.address == to {
            return Err(io::Error::other(
                "a peer message needs text and a different recipient",
            ));
        }
        let dir = self.directory_for(to)?;
        let _guard =
            safe_io::ResourceLock::acquire(dir.join("mail.lock")).map_err(io::Error::other)?;
        let (root, plan) = if from_project.is_none() {
            let hook_harness = crate::harness_install::registry::quirk_any(&from.harness)
                .map_or(from.harness.as_str(), |q| q.id);
            (
                roots::latest_root(&self.project).map_err(io::Error::other)?,
                todo_federation::bound_plan_id(&self.project, hook_harness, &from.session),
            )
        } else {
            (None, None)
        };
        let links = match link_input {
            Some(_) if from_project.is_some() => {
                return Err(io::Error::other(
                    "cross-project notices cannot link a local exchange",
                ));
            }
            Some(input) => {
                let links = self.resolve_links(&from, to, kind, input, plan.as_deref())?;
                if links.is_empty() {
                    None
                } else if invalid_links(&links, thread, kind) {
                    return Err(io::Error::other("invalid peer relationship"));
                } else {
                    Some(links)
                }
            }
            None => None,
        };
        if let Some(existing) = self.lookup(to, thread)? {
            let message = existing.message;
            let legacy_compatible = message.links.is_none()
                && (kind == Kind::Reply
                    || links.as_ref().is_none_or(|links| {
                        links.responds_to.is_none()
                            && links.relation.is_none()
                            && links.worker_launch.is_none()
                            && links.delegation.is_none()
                    }));
            if message.from.address == from.address
                && (message.text == text || message.is_delegation_notice())
                && message.kind == kind
                && message.mode == mode
                && message.one_way == one_way
                && message.from_project.as_ref().map(|p| &p.id)
                    == from_project.as_ref().map(|p| &p.id)
                && message.work_id.as_deref() == work_id
                && (message.links == links || legacy_compatible)
            {
                return Ok(message);
            }
            return Err(io::Error::other(
                "this question ID already has a different message",
            ));
        }
        let reopen_on_delivery =
            from.harness != "stateroot" || from.session.starts_with("schedule/");
        let message = Message {
            reopen_on_delivery,
            thread: thread.into(),
            kind,
            to: to.into(),
            sent_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
            root,
            plan,
            from,
            text: text.into(),
            mode,
            one_way,
            from_project,
            links,
            work_id: work_id.map(str::to_owned),
        };
        safe_io::atomic_replace_json(
            &dir.join("pending").join(format!("{thread}.json")),
            &serde_json::to_value(&message)?,
        )?;
        Ok(message)
    }

    pub fn ask(&self, from: &Peer, to: &str, text: &str, request_id: Uuid) -> io::Result<Message> {
        self.start(from, to, text, request_id, DeliveryMode::Followup, false)
    }

    pub fn start(
        &self,
        from: &Peer,
        to: &str,
        text: &str,
        request_id: Uuid,
        mode: DeliveryMode,
        one_way: bool,
    ) -> io::Result<Message> {
        self.start_linked(from, to, text, request_id, mode, one_way, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_linked(
        &self,
        from: &Peer,
        to: &str,
        text: &str,
        request_id: Uuid,
        mode: DeliveryMode,
        one_way: bool,
        links: Option<LinkInput>,
    ) -> io::Result<Message> {
        let sender = self.own(&from.address, Some(&from.harness))?;
        let recipient = self
            .registration(to)?
            .ok_or_else(|| io::Error::other("unknown recipient in this project"))?;
        Self::require_distinct_session(&sender, &recipient)?;
        self.send(
            sender,
            to,
            &format!("{}@{to}", request_id.simple()),
            Kind::Question,
            text,
            mode,
            one_way,
            None,
            links,
            None,
        )
    }

    fn require_distinct_session(sender: &Peer, recipient: &Peer) -> io::Result<()> {
        // Addresses are scoped to project and fork. Check native identity
        // before replacing the sender with the destination's relay address.
        if sender.harness == recipient.harness && sender.session == recipient.session {
            return Err(io::Error::other(format!(
                "Peer {} is your own {} session {}. Select a different recipient from the destination project's peer list. No message sent.",
                recipient.address, sender.harness, sender.session
            )));
        }
        Ok(())
    }

    /// Copy only the supplied notice and sender identity into the destination.
    /// Each participant keeps their existing session and project registration.
    pub fn notify_from_project(
        &self,
        source: &Self,
        sender: &Peer,
        to: &str,
        text: &str,
        request_id: Uuid,
        mode: DeliveryMode,
    ) -> io::Result<Message> {
        self.project_notice(source, sender, to, text, request_id, mode, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn project_notice(
        &self,
        source: &Self,
        sender: &Peer,
        to: &str,
        text: &str,
        request_id: Uuid,
        mode: DeliveryMode,
        work_id: Option<&str>,
    ) -> io::Result<Message> {
        if self.project_id == source.project_id {
            return Err(io::Error::other(
                "use peer notify without --to-project within the same project",
            ));
        }
        let sender = source.own(&sender.address, Some(&sender.harness))?;
        if !valid_address(to) {
            return Err(io::Error::other(
                "cross-project notices require an exact peer address from the destination project",
            ));
        }
        let recipient = self
            .registration(to)?
            .ok_or_else(|| io::Error::other("unknown peer address in the destination project"))?;
        Self::require_distinct_session(&sender, &recipient)?;
        // Keep a valid local one-way envelope so older hook readers can still
        // present it. The origin carries the verified remote session identity.
        let session = format!("project-notice-{}", sender.address);
        let relay = Peer {
            address: self.address("stateroot", &session, None),
            harness: "stateroot".into(),
            session,
            fork: None,
            registered_at: sender.registered_at.clone(),
        };
        self.send(
            relay,
            to,
            &format!("{}@{to}", request_id.simple()),
            Kind::Question,
            text,
            mode,
            true,
            Some(PeerProject {
                id: source.project_id.clone(),
                name: source.project_name.clone(),
                sender,
            }),
            None,
            work_id,
        )
    }

    /// A service trigger can address the creating agent itself. It has no
    /// selectable chat address and cannot impersonate an earlier conversation.
    pub fn scheduler(&self, schedule: &str) -> Peer {
        let session = format!("schedule/{schedule}");
        Peer {
            address: self.address("stateroot", &session, self.fork.as_deref()),
            harness: "stateroot".into(),
            session,
            fork: self.fork.clone(),
            registered_at: local_store::now_rfc3339(),
        }
    }

    pub fn schedule_notice(
        &self,
        schedule: &str,
        to: &str,
        text: &str,
        request: Uuid,
    ) -> io::Result<Message> {
        self.resolve_recipient(to)?;
        self.send(
            self.scheduler(schedule),
            to,
            &format!("{}@{to}", request.simple()),
            Kind::Question,
            text,
            DeliveryMode::Followup,
            true,
            None,
            None,
            None,
        )
    }

    /// Internal one-way notice, attributed to StateRoot. This source does
    /// not register an address that can be selected as an agent recipient.
    pub fn delegation_notice(&self, to: &str, text: &str, request_id: Uuid) -> io::Result<Message> {
        self.system_notice(to, text, request_id, None)
    }

    pub fn system_notice(
        &self,
        to: &str,
        text: &str,
        request_id: Uuid,
        work_id: Option<&str>,
    ) -> io::Result<Message> {
        self.own(to, None)?;
        let sender = Peer {
            address: self.address("stateroot", "delegation", self.fork.as_deref()),
            harness: "stateroot".into(),
            session: "delegation".into(),
            fork: self.fork.clone(),
            registered_at: local_store::now_rfc3339(),
        };
        self.send(
            sender,
            to,
            &format!("{}@{to}", request_id.simple()),
            Kind::Question,
            text,
            DeliveryMode::Followup,
            true,
            None,
            None,
            work_id,
        )
    }

    pub fn reply(&self, from: &Peer, thread: &str, text: &str) -> io::Result<Message> {
        self.reply_with_mode(from, thread, text, DeliveryMode::Followup)
    }

    pub fn reply_with_mode(
        &self,
        from: &Peer,
        thread: &str,
        text: &str,
        mode: DeliveryMode,
    ) -> io::Result<Message> {
        if question_recipient(thread)? != from.address {
            return Err(io::Error::other("only the addressed peer can reply"));
        }
        let question = self
            .lookup(&from.address, thread)?
            .ok_or_else(|| io::Error::other("peer question not found"))?;
        if question.message.one_way {
            return Err(io::Error::other(
                "this is a one-way notice; acknowledge it instead",
            ));
        }
        let reply = self.send(
            self.own(&from.address, Some(&from.harness))?,
            &question.message.from.address,
            thread,
            Kind::Reply,
            text,
            mode,
            false,
            None,
            Some(LinkInput {
                relation: Some(Relation::Return),
                responds_to: Some(thread.to_owned()),
                ..LinkInput::default()
            }),
            None,
        )?;
        self.acknowledge(from, thread)?;
        Ok(reply)
    }

    pub fn thread(&self, thread: &str) -> io::Result<Thread> {
        let question = self
            .lookup(question_recipient(thread)?, thread)?
            .ok_or_else(|| io::Error::other("peer question not found in this project"))?;
        let reply = if question.message.one_way {
            None
        } else {
            self.lookup(&question.message.from.address, thread)?
        };
        Ok(Thread { question, reply })
    }

    pub fn delivery(&self, msg: &Message) -> io::Result<Delivery> {
        self.lookup(&msg.to, &msg.thread)?
            .filter(|leg| leg.message.kind == msg.kind)
            .ok_or_else(|| io::Error::other("recorded peer delivery unavailable"))
    }

    /// Read each participating mailbox at most once. Partial discovery must be
    /// reported even if the caller has room for more results.
    pub fn related_threads(
        &self,
        seeds: &[String],
        limit: usize,
    ) -> io::Result<(Vec<String>, bool)> {
        use std::collections::{BTreeMap, BTreeSet};
        let mut participants = BTreeSet::new();
        for seed in seeds {
            let question = self.thread(seed)?.question.message;
            participants.insert(question.to);
            if valid_address(&question.from.address) {
                participants.insert(question.from.address);
            }
        }
        let mut remaining = 4096_usize;
        let mut related = BTreeMap::<String, BTreeSet<String>>::new();
        let mut partial = false;
        'scan: for recipient in participants {
            let dir = self.directory_for(&recipient)?;
            for folder in ["pending", "presented"] {
                let entries = match fs::read_dir(dir.join(folder)) {
                    Ok(entries) => entries,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e),
                };
                for entry in entries {
                    if remaining == 0 {
                        partial = true;
                        break 'scan;
                    }
                    remaining -= 1;
                    let path = entry?.path();
                    let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    if path.extension().is_none_or(|ext| ext != "json")
                        || question_recipient(name).ok() != Some(&recipient)
                    {
                        continue;
                    }
                    let Ok(Some(msg)) = read::<Message>(&path) else {
                        partial = true;
                        continue;
                    };
                    if msg.thread != name || msg.to != recipient || msg.kind != Kind::Question {
                        continue;
                    }
                    if let Some(parent) = msg.links.and_then(|links| links.responds_to) {
                        related
                            .entry(parent.clone())
                            .or_default()
                            .insert(msg.thread.clone());
                        related.entry(msg.thread).or_default().insert(parent);
                    }
                }
            }
        }
        let mut selected = seeds.to_vec();
        let mut seen = seeds.iter().cloned().collect::<BTreeSet<_>>();
        let mut cursor = 0;
        while cursor < selected.len() {
            for next in related.get(&selected[cursor]).into_iter().flatten() {
                if seen.insert(next.clone()) {
                    if selected.len() == limit {
                        return Ok((selected, true));
                    }
                    selected.push(next.clone());
                }
            }
            cursor += 1;
        }
        Ok((selected, partial))
    }

    pub fn inbox(&self, peer: &Peer, limit: usize) -> io::Result<Vec<Message>> {
        let mut ids = Vec::new();
        for entry in fs::read_dir(self.pending_dir(peer)?)? {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "json") {
                if let Some(id) = path.file_stem().and_then(|s| s.to_str()) {
                    ids.push(id.to_owned());
                }
            }
        }
        ids.sort_unstable();
        let mut messages = Vec::new();
        for id in ids {
            if let Some(delivery) = self.lookup(&peer.address, &id)? {
                if !delivery.presented {
                    messages.push(delivery.message);
                }
            }
        }
        // Delivery order is oldest first, with a stable identity tie-break so
        // restart recovery offers the same sequence every time.
        messages.sort_by(|a, b| {
            let at = chrono::DateTime::parse_from_rfc3339(&a.sent_at).ok();
            let bt = chrono::DateTime::parse_from_rfc3339(&b.sent_at).ok();
            at.cmp(&bt)
                .then_with(|| a.sent_at.cmp(&b.sent_at))
                .then_with(|| a.thread.cmp(&b.thread))
        });
        messages.truncate(limit);
        Ok(messages)
    }

    /// The receipt means that a transport offered the message, or its recipient
    /// acknowledged it. It makes no claim about model comprehension.
    pub fn acknowledge(&self, peer: &Peer, thread: &str) -> io::Result<()> {
        if self.fork != peer.fork
            || self.address(&peer.harness, &peer.session, self.fork.as_deref()) != peer.address
        {
            return Err(io::Error::other(
                "only the receiving checkout can acknowledge a peer message",
            ));
        }
        let dir = self.directory_for(&peer.address)?;
        let _guard =
            safe_io::ResourceLock::acquire(dir.join("mail.lock")).map_err(io::Error::other)?;
        let delivery = self
            .lookup(&peer.address, thread)?
            .ok_or_else(|| io::Error::other("this peer has no such message"))?;
        if !delivery.presented {
            let name = format!("{thread}.json");
            fs::rename(
                dir.join("pending").join(&name),
                dir.join("presented").join(name),
            )?;
        }
        Ok(())
    }
}
