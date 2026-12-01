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
}

#[derive(Debug, Serialize)]
pub struct Delivery {
    pub message: Message,
    pub presented: bool,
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
            fork,
        })
    }

    fn address(&self, harness: &str, session: &str, fork: Option<&str>) -> String {
        let identity = serde_json::to_vec(&(&self.project_id, fork, harness, session))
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
    pub fn try_presentation(
        &self,
        peer: &Peer,
    ) -> io::Result<Option<safe_io::ResourceMutationGuard>> {
        if fs::read_dir(self.pending_dir(peer)?)?
            .next()
            .transpose()?
            .is_none()
        {
            return Ok(None);
        }
        safe_io::ResourceMutationGuard::acquire(
            self.directory_for(&peer.address)?.join("presentation"),
        )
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

    pub fn peers(&self) -> io::Result<Vec<Peer>> {
        let dirs = match fs::read_dir(&self.directory) {
            Ok(dirs) => dirs,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut peers = Vec::new();
        for dir in dirs {
            let name = dir?.file_name();
            if let Some(address) = name.to_str().filter(|s| valid_address(s)) {
                if let Some(peer) = self.registration(address)? {
                    peers.push(peer);
                }
            }
        }
        peers.sort_by(|a, b| {
            (&a.fork, &a.harness, &a.session).cmp(&(&b.fork, &b.harness, &b.session))
        });
        Ok(peers)
    }

    pub fn own(&self, address: &str, actor: Option<&str>) -> io::Result<Peer> {
        let peer = self
            .registration(address)?
            .ok_or_else(|| io::Error::other("unknown peer in this project"))?;
        if self.fork != peer.fork
            || actor.is_some_and(|actor| harness_identity::normalize(actor) != peer.harness)
        {
            return Err(io::Error::other(
                "the peer belongs to another checkout or harness",
            ));
        }
        Ok(peer)
    }

    pub fn bind_kimi_web(&self, address: &str, route: &KimiWebWake) -> io::Result<()> {
        let peer = self.own(address, Some("kimi"))?;
        let path = self.directory_for(&peer.address)?.join("kimi-web.json");
        safe_io::atomic_replace_json(&path, &serde_json::to_value(route)?)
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
        let peer = self
            .registration(address)?
            .filter(|peer| peer.harness == harness)
            .ok_or_else(|| io::Error::other("wake binding has no matching peer"))?;
        let owner = roots::retained_storage_owner(&self.project).map_err(io::Error::other)?;
        let checkout = match &peer.fork {
            Some(fork) => roots::registered_worktree_path(&owner, fork)
                .ok_or_else(|| io::Error::other("The receiving worktree is unavailable"))?,
            None => owner,
        };
        Ok((peer, checkout))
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
                if message.thread != thread
                    || message.to != recipient
                    || message.from.address == recipient
                    || self.address(
                        &message.from.harness,
                        &message.from.session,
                        message.from.fork.as_deref(),
                    ) != message.from.address
                    || match message.kind {
                        Kind::Question => target != recipient,
                        Kind::Reply => target != message.from.address,
                    }
                {
                    return Err(io::Error::other("peer message identity mismatch"));
                }
                return Ok(Some(Delivery { message, presented }));
            }
        }
        Ok(None)
    }

    fn send(
        &self,
        from: &Peer,
        to: &str,
        thread: &str,
        kind: Kind,
        text: &str,
    ) -> io::Result<Message> {
        let from = self.own(&from.address, Some(&from.harness))?;
        if text.trim().is_empty() || from.address == to {
            return Err(io::Error::other(
                "a peer message needs text and a different recipient",
            ));
        }
        let dir = self.directory_for(to)?;
        let _guard =
            safe_io::ResourceLock::acquire(dir.join("mail.lock")).map_err(io::Error::other)?;
        if let Some(existing) = self.lookup(to, thread)? {
            let message = existing.message;
            if message.from.address == from.address && message.text == text && message.kind == kind
            {
                return Ok(message);
            }
            return Err(io::Error::other(
                "this question ID already has a different message",
            ));
        }
        let hook_harness = crate::harness_install::registry::quirk_any(&from.harness)
            .map_or(from.harness.as_str(), |q| q.id);
        let message = Message {
            thread: thread.into(),
            kind,
            to: to.into(),
            sent_at: local_store::now_rfc3339(),
            root: roots::latest_root(&self.project).map_err(io::Error::other)?,
            plan: todo_federation::bound_plan_id(&self.project, hook_harness, &from.session),
            from,
            text: text.into(),
        };
        safe_io::atomic_replace_json(
            &dir.join("pending").join(format!("{thread}.json")),
            &serde_json::to_value(&message)?,
        )?;
        Ok(message)
    }

    pub fn ask(&self, from: &Peer, to: &str, text: &str, request_id: Uuid) -> io::Result<Message> {
        if self.registration(to)?.is_none() {
            return Err(io::Error::other("unknown recipient in this project"));
        }
        self.send(
            from,
            to,
            &format!("{}@{to}", request_id.simple()),
            Kind::Question,
            text,
        )
    }

    pub fn reply(&self, from: &Peer, thread: &str, text: &str) -> io::Result<Message> {
        if question_recipient(thread)? != from.address {
            return Err(io::Error::other("only the addressed peer can reply"));
        }
        let question = self
            .lookup(&from.address, thread)?
            .ok_or_else(|| io::Error::other("peer question not found"))?;
        let reply = self.send(
            from,
            &question.message.from.address,
            thread,
            Kind::Reply,
            text,
        )?;
        self.acknowledge(from, thread)?;
        Ok(reply)
    }

    pub fn thread(&self, thread: &str) -> io::Result<Thread> {
        let question = self
            .lookup(question_recipient(thread)?, thread)?
            .ok_or_else(|| io::Error::other("peer question not found in this project"))?;
        let reply = self.lookup(&question.message.from.address, thread)?;
        Ok(Thread { question, reply })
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
        for id in ids.into_iter().take(limit) {
            if let Some(delivery) = self.lookup(&peer.address, &id)? {
                if !delivery.presented {
                    messages.push(delivery.message);
                }
            }
        }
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
