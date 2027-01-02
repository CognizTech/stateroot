use super::{
    question_recipient, valid_address, Delivery, DeliveryMode, Kind, LinkInput, Links, Mailbox,
    Message, Peer, PeerProject, Relation, Thread,
};
use crate::{config, path_identity, safe_io};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};
use uuid::Uuid;

const POINTER_SCHEMA: &str = "stateroot.peer.project-exchange.v1";

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct ExchangePointer {
    schema: String,
    thread: String,
    source_project: String,
    source_sender: Peer,
    destination_project: String,
    destination_recipient: Peer,
}

pub struct ProjectQuestion {
    pub message: Message,
    pub created: bool,
}

pub struct ProjectReply {
    pub message: Message,
    pub origin: Mailbox,
    pub created: bool,
}

fn valid_project_id(id: &str) -> bool {
    !id.trim().is_empty() && id.len() <= 256 && !id.chars().any(char::is_control)
}

fn valid_peer(peer: &Peer) -> bool {
    !peer.harness.trim().is_empty()
        && !peer.session.trim().is_empty()
        && peer.session != "unknown"
        && valid_address(&peer.address)
        && peer
            .fork
            .as_deref()
            .is_none_or(|fork| !fork.is_empty() && !fork.chars().any(char::is_control))
}

fn same_peer_identity(left: &Peer, right: &Peer) -> bool {
    left.address == right.address
        && left.harness == right.harness
        && left.session == right.session
        && left.fork == right.fork
}

fn validate_pointer(pointer: &ExchangePointer, thread: &str) -> io::Result<()> {
    let (request, recipient) = thread
        .split_once('@')
        .ok_or_else(|| io::Error::other("invalid peer question ID"))?;
    if pointer.schema != POINTER_SCHEMA
        || pointer.thread != thread
        || !valid_project_id(&pointer.source_project)
        || !valid_project_id(&pointer.destination_project)
        || pointer.source_project == pointer.destination_project
        || !valid_peer(&pointer.source_sender)
        || !valid_peer(&pointer.destination_recipient)
        || (pointer.source_sender.harness == pointer.destination_recipient.harness
            && pointer.source_sender.session == pointer.destination_recipient.session)
        || !valid_address(request)
        || recipient != pointer.destination_recipient.address
        || Mailbox::project_address(
            &pointer.source_project,
            &pointer.source_sender.harness,
            &pointer.source_sender.session,
            pointer.source_sender.fork.as_deref(),
        ) != pointer.source_sender.address
        || Mailbox::project_address(
            &pointer.destination_project,
            &pointer.destination_recipient.harness,
            &pointer.destination_recipient.session,
            pointer.destination_recipient.fork.as_deref(),
        ) != pointer.destination_recipient.address
    {
        return Err(io::Error::other("invalid cross-project exchange pointer"));
    }
    Ok(())
}

fn pointer_path(mail: &Mailbox, folder: &str, thread: &str) -> io::Result<PathBuf> {
    question_recipient(thread)?;
    Ok(mail
        .directory
        .join("project")
        .join(folder)
        .join(format!("{thread}.json")))
}

fn outgoing_path(mail: &Mailbox, thread: &str) -> io::Result<PathBuf> {
    pointer_path(mail, "outgoing", thread)
}

fn incoming_path(mail: &Mailbox, thread: &str) -> io::Result<PathBuf> {
    pointer_path(mail, "incoming", thread)
}

fn ensure_pointer(path: &Path, pointer: &ExchangePointer) -> io::Result<()> {
    validate_pointer(pointer, &pointer.thread)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let _guard =
        safe_io::ResourceLock::acquire(path.with_extension("lock")).map_err(io::Error::other)?;
    if let Some(existing) = super::read::<ExchangePointer>(path)? {
        if existing == *pointer {
            return Ok(());
        }
        return Err(io::Error::other("cross-project exchange pointer mismatch"));
    }
    safe_io::atomic_replace_json(path, &serde_json::to_value(pointer)?)
}

fn registered_project(config_dir: &Path, project_id: &str) -> io::Result<PathBuf> {
    if !valid_project_id(project_id) {
        return Err(io::Error::other("invalid project identity"));
    }
    let registry = config::load_registry(config_dir).map_err(io::Error::other)?;
    let mut matches = registry
        .projects
        .iter()
        .filter(|(_, entry)| entry.project_id == project_id)
        .map(|(path, _)| PathBuf::from(path));
    let Some(path) = matches.next() else {
        return Err(io::Error::other(format!(
            "project {project_id} is not registered locally"
        )));
    };
    if matches.next().is_some() {
        return Err(io::Error::other(format!(
            "project {project_id} has ambiguous local registration"
        )));
    }
    let resolved = path_identity::resolve_existing_dir(&path).unwrap_or(path);
    if !resolved.is_dir() {
        return Err(io::Error::other(format!(
            "registered project {project_id} is unavailable"
        )));
    }
    Ok(resolved)
}

fn open_registered(config_dir: &Path, project_id: &str) -> io::Result<Mailbox> {
    let path = registered_project(config_dir, project_id)?;
    let mail = Mailbox::open(&path)?;
    if mail.project_id != project_id {
        return Err(io::Error::other(format!(
            "registered project identity mismatch for {project_id}"
        )));
    }
    Ok(mail)
}

fn verify_registered(mail: &Mailbox, peer: &Peer) -> io::Result<()> {
    let registered = mail
        .registration(&peer.address)?
        .ok_or_else(|| io::Error::other("registered peer is unavailable"))?;
    if !same_peer_identity(&registered, peer) {
        return Err(io::Error::other("registered peer identity changed"));
    }
    Ok(())
}

fn invalid_project_reply_links(links: &Option<Links>, thread: &str) -> bool {
    let Some(links) = links else {
        return true;
    };
    let Some((request, recipient)) = thread.split_once('@') else {
        return true;
    };
    if !valid_address(request) || !valid_address(recipient) {
        return true;
    }
    links.responds_to.as_deref() != Some(thread)
        || links.relation != Some(Relation::Return)
        || links.request.as_deref() != Some(request)
        || links.worker_launch.is_some()
        || links.worker_attempt.is_some()
        || links.delegation.is_some()
        || links.plan.is_some()
        || links.fork.is_some()
}

pub(super) fn invalid_origin(project_id: &str, message: &Message) -> bool {
    let Some(project) = message.from_project.as_ref() else {
        return false;
    };
    match (message.one_way, message.kind) {
        (true, Kind::Question) => {
            project.id.is_empty()
                || project.id == project_id
                || message.from.harness != "stateroot"
                || message.from.session != format!("project-notice-{}", project.sender.address)
                || Mailbox::project_address(
                    &project.id,
                    &project.sender.harness,
                    &project.sender.session,
                    project.sender.fork.as_deref(),
                ) != project.sender.address
        }
        (false, Kind::Question) => {
            project.id.is_empty()
                || project.id == project_id
                || !valid_project_id(&project.id)
                || !valid_peer(&project.sender)
                || !same_peer_identity(&message.from, &project.sender)
                || message.work_id.is_some()
                || message.root.is_some()
                || message.plan.is_some()
                || message.links.is_some()
                || Mailbox::project_address(
                    &project.id,
                    &project.sender.harness,
                    &project.sender.session,
                    project.sender.fork.as_deref(),
                ) != project.sender.address
        }
        (false, Kind::Reply) => {
            project.id.is_empty()
                || project.id == project_id
                || !valid_project_id(&project.id)
                || !valid_peer(&project.sender)
                || !same_peer_identity(&message.from, &project.sender)
                || message.work_id.is_some()
                || message.root.is_some()
                || message.plan.is_some()
                || invalid_project_reply_links(&message.links, &message.thread)
                || Mailbox::project_address(
                    &project.id,
                    &project.sender.harness,
                    &project.sender.session,
                    project.sender.fork.as_deref(),
                ) != project.sender.address
        }
        (true, Kind::Reply) => true,
    }
}

pub(super) fn reply_links(thread: &str, input: LinkInput) -> io::Result<Links> {
    if input.worker_launch.is_some()
        || input.worker_attempt.is_some()
        || input.delegation.is_some()
        || !matches!(input.relation, None | Some(Relation::Return))
        || input.responds_to.as_deref() != Some(thread)
    {
        return Err(io::Error::other(
            "cross-project replies only return to the original question",
        ));
    }
    let (request, recipient) = thread
        .split_once('@')
        .ok_or_else(|| io::Error::other("invalid peer question ID"))?;
    if !valid_address(request) || !valid_address(recipient) {
        return Err(io::Error::other("invalid peer question ID"));
    }
    Ok(Links {
        responds_to: Some(thread.to_owned()),
        relation: Some(Relation::Return),
        request: Some(request.to_owned()),
        ..Links::default()
    })
}

fn validate_question_message(message: &Message, pointer: &ExchangePointer) -> io::Result<()> {
    let origin = message
        .from_project
        .as_ref()
        .ok_or_else(|| io::Error::other("cross-project question identity mismatch"))?;
    if message.thread != pointer.thread
        || message.kind != Kind::Question
        || message.one_way
        || message.to != pointer.destination_recipient.address
        || message.work_id.is_some()
        || message.root.is_some()
        || message.plan.is_some()
        || message.links.is_some()
        || origin.id != pointer.source_project
        || !same_peer_identity(&origin.sender, &pointer.source_sender)
        || !same_peer_identity(&message.from, &pointer.source_sender)
    {
        return Err(io::Error::other("cross-project question identity mismatch"));
    }
    Ok(())
}

fn validate_reply_message(message: &Message, pointer: &ExchangePointer) -> io::Result<()> {
    let origin = message
        .from_project
        .as_ref()
        .ok_or_else(|| io::Error::other("cross-project reply identity mismatch"))?;
    if message.thread != pointer.thread
        || message.kind != Kind::Reply
        || message.one_way
        || message.to != pointer.source_sender.address
        || message.work_id.is_some()
        || message.root.is_some()
        || message.plan.is_some()
        || origin.id != pointer.destination_project
        || !same_peer_identity(&origin.sender, &pointer.destination_recipient)
        || !same_peer_identity(&message.from, &pointer.destination_recipient)
        || invalid_project_reply_links(&message.links, &message.thread)
    {
        return Err(io::Error::other("cross-project reply identity mismatch"));
    }
    Ok(())
}

fn verified_question_and_source(
    destination: &Mailbox,
    config_dir: &Path,
    thread: &str,
    question: &Delivery,
) -> io::Result<(ExchangePointer, Mailbox)> {
    let pointer = super::read::<ExchangePointer>(&incoming_path(destination, thread)?)?
        .ok_or_else(|| io::Error::other("cross-project question has no verified local pointer"))?;
    validate_pointer(&pointer, thread)?;
    if pointer.destination_project != destination.project_id
        || pointer.destination_recipient.address != question.message.to
    {
        return Err(io::Error::other("cross-project question identity mismatch"));
    }
    validate_question_message(&question.message, &pointer)?;
    let recipient = destination
        .registration(&pointer.destination_recipient.address)?
        .ok_or_else(|| io::Error::other("destination recipient is unavailable"))?;
    if !same_peer_identity(&recipient, &pointer.destination_recipient) {
        return Err(io::Error::other("destination recipient identity changed"));
    }
    let source = open_registered(config_dir, &pointer.source_project)?;
    verify_registered(&source, &pointer.source_sender)?;
    Ok((pointer, source))
}

fn lookup_reply(origin: &Mailbox, pointer: &ExchangePointer) -> io::Result<Option<Delivery>> {
    let Some(reply) = origin.lookup(&pointer.source_sender.address, &pointer.thread)? else {
        return Ok(None);
    };
    validate_reply_message(&reply.message, pointer)?;
    Ok(Some(reply))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn reply_confirmed(
    destination: &Mailbox,
    config_dir: &Path,
    from: &Peer,
    thread: &str,
    question: &Delivery,
    text: &str,
    mode: DeliveryMode,
    prepared: &[super::attachments::PreparedAttachment],
) -> io::Result<ProjectReply> {
    if question_recipient(thread)? != from.address {
        return Err(io::Error::other("only the addressed peer can reply"));
    }
    if question.message.from_project.is_none() {
        return Err(io::Error::other("peer question not found"));
    }
    if question.message.one_way {
        return Err(io::Error::other(
            "this is a one-way notice; acknowledge it instead",
        ));
    }
    if question.message.kind != Kind::Question {
        return Err(io::Error::other("invalid cross-project question"));
    }
    let from_own = destination.own(&from.address, Some(&from.harness))?;
    let (pointer, source) =
        verified_question_and_source(destination, config_dir, thread, question)?;
    if !same_peer_identity(&pointer.destination_recipient, &from_own) {
        return Err(io::Error::other("cross-project reply recipient changed"));
    }
    // A receiver cannot manufacture the sender's half of a return route.
    let original = super::read::<ExchangePointer>(&outgoing_path(&source, thread)?)?;
    if original.as_ref() != Some(&pointer) {
        return Err(io::Error::other(
            "original project question binding is unavailable or changed",
        ));
    }
    let (reply, created) = source.send(
        from_own.clone(),
        &pointer.source_sender.address,
        thread,
        Kind::Reply,
        text,
        mode,
        false,
        Some(PeerProject {
            id: destination.project_id.clone(),
            name: destination.project_name.clone(),
            sender: from_own.clone(),
        }),
        Some(LinkInput {
            relation: Some(Relation::Return),
            responds_to: Some(thread.to_owned()),
            ..LinkInput::default()
        }),
        None,
        prepared,
    )?;
    destination.acknowledge(&from_own, thread)?;
    Ok(ProjectReply {
        message: reply,
        origin: source,
        created,
    })
}

pub(super) fn thread_with_config(
    mail: &Mailbox,
    config_dir: Option<&Path>,
    thread: &str,
) -> io::Result<Thread> {
    let recipient = question_recipient(thread)?;
    if let Some(question) = mail.lookup(recipient, thread)? {
        let reply = if question.message.one_way {
            None
        } else if question.message.from_project.is_some() {
            let config = config_or_env(config_dir)?;
            let (pointer, source) = verified_question_and_source(mail, &config, thread, &question)?;
            lookup_reply(&source, &pointer)?
        } else {
            mail.lookup(&question.message.from.address, thread)?
        };
        return Ok(Thread { question, reply });
    }
    let Some(pointer) = super::read::<ExchangePointer>(&outgoing_path(mail, thread)?)? else {
        return Err(io::Error::other("peer question not found in this project"));
    };
    validate_pointer(&pointer, thread)?;
    if pointer.source_project != mail.project_id {
        return Err(io::Error::other(
            "cross-project question pointer belongs to another project",
        ));
    }
    verify_registered(mail, &pointer.source_sender)?;
    let config = config_or_env(config_dir)?;
    let destination = open_registered(&config, &pointer.destination_project)?;
    verify_registered(&destination, &pointer.destination_recipient)?;
    let question = destination
        .lookup(&pointer.destination_recipient.address, thread)?
        .ok_or_else(|| {
            io::Error::other("cross-project question is unavailable in its destination project")
        })?;
    validate_question_message(&question.message, &pointer)?;
    let reply = lookup_reply(mail, &pointer)?;
    Ok(Thread { question, reply })
}

pub(super) fn thread(mail: &Mailbox, thread: &str) -> io::Result<Thread> {
    thread_with_config(mail, None, thread)
}

fn config_or_env(config_dir: Option<&Path>) -> io::Result<PathBuf> {
    match config_dir {
        Some(config_dir) => Ok(config_dir.to_path_buf()),
        None => config::config_dir().map_err(io::Error::other),
    }
}

impl Mailbox {
    /// Refuse a copied project manifest and any ambiguous return route.
    /// Resolve registry aliases using the same Windows/WSL rules in both directions.
    pub fn require_registered_owner(&self, config_dir: &Path) -> io::Result<()> {
        let registered = open_registered(config_dir, &self.project_id)?;
        let owner = |m: &Mailbox| {
            crate::roots::retained_storage_owner(&m.project).map_err(io::Error::other)
        };
        if !path_identity::same_directory(&owner(&registered)?, &owner(self)?)? {
            return Err(io::Error::other(
                "project identity differs from its registered checkout",
            ));
        }
        Ok(())
    }

    pub fn ask_from_project(
        &self,
        source: &Self,
        sender: &Peer,
        to: &str,
        text: &str,
        request_id: Uuid,
        mode: DeliveryMode,
    ) -> io::Result<Message> {
        self.ask_from_project_report(source, sender, to, text, request_id, mode, &[])
            .map(|question| question.message)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn ask_from_project_report(
        &self,
        source: &Self,
        sender: &Peer,
        to: &str,
        text: &str,
        request_id: Uuid,
        mode: DeliveryMode,
        paths: &[PathBuf],
    ) -> io::Result<ProjectQuestion> {
        if self.project_id == source.project_id {
            return Err(io::Error::other(
                "use peer ask without --to-project within the same project",
            ));
        }
        let sender = source.own(&sender.address, Some(&sender.harness))?;
        if !valid_address(to) {
            return Err(io::Error::other(
                "cross-project questions require an exact peer address from the destination project",
            ));
        }
        let recipient = self
            .registration(to)?
            .ok_or_else(|| io::Error::other("unknown peer address in the destination project"))?;
        Self::require_distinct_session(&sender, &recipient)?;
        let thread = format!("{}@{to}", request_id.simple());
        let prepared = super::attachments::prepare_paths(paths)?;
        if text.trim().is_empty() {
            return Err(io::Error::other("a peer question needs text"));
        }
        let pointer = ExchangePointer {
            schema: POINTER_SCHEMA.into(),
            thread: thread.clone(),
            source_project: source.project_id.clone(),
            source_sender: sender.clone(),
            destination_project: self.project_id.clone(),
            destination_recipient: recipient,
        };
        validate_pointer(&pointer, &thread)?;
        ensure_pointer(&outgoing_path(source, &thread)?, &pointer)?;
        ensure_pointer(&incoming_path(self, &thread)?, &pointer)?;
        let (message, created) = self.send(
            sender.clone(),
            to,
            &thread,
            Kind::Question,
            text,
            mode,
            false,
            Some(PeerProject {
                id: source.project_id.clone(),
                name: source.project_name.clone(),
                sender: sender.clone(),
            }),
            None,
            None,
            &prepared,
        )?;
        Ok(ProjectQuestion { message, created })
    }

    pub fn reply_from_project(
        &self,
        config_dir: &Path,
        from: &Peer,
        thread: &str,
        text: &str,
        mode: DeliveryMode,
        paths: &[PathBuf],
    ) -> io::Result<Option<ProjectReply>> {
        let Ok(recipient) = question_recipient(thread) else {
            return Ok(None);
        };
        if recipient != from.address {
            return Ok(None);
        }
        let Some(question) = self.lookup(&from.address, thread)? else {
            return Ok(None);
        };
        if question.message.from_project.is_none() || question.message.one_way {
            return Ok(None);
        }
        reply_confirmed(
            self,
            config_dir,
            from,
            thread,
            &question,
            text,
            mode,
            &super::attachments::prepare_paths(paths)?,
        )
        .map(Some)
    }

    pub fn thread_in(&self, config_dir: &Path, thread: &str) -> io::Result<Thread> {
        thread_with_config(self, Some(config_dir), thread)
    }
}
