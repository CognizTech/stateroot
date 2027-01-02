//! Retry resolution is separate from transport presentation. Only an exact
//! retained attempt in the caller's checkout can retire a system notice.
use super::*;
use crate::delegation_status::{self, SCHEMA_V2};
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeReason {
    Superseded,
    Reviewed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NoticeResolution {
    pub reason: NoticeReason,
    pub message_digest: String,
    pub delegation: String,
    pub attempt: u64,
    pub worker_launch: String,
    pub superseded_by: Option<u64>,
}

impl Delivery {
    pub fn pending(&self) -> bool {
        !self.presented && self.resolution.is_none()
    }
}

fn valid_key(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

fn launch(row: &Value) -> Option<Uuid> {
    Uuid::parse_str(row["worker_launch"].as_str()?)
        .ok()
        .filter(|id| !id.is_nil())
}

/// Only StateRoot's own historical envelope can use this compatibility
/// path. The prefix is a locator, never proof. Compare the entire rendered
/// outcome with the exact stored attempt before acting.
fn locator(message: &Message) -> Option<(&str, u64, Option<&str>)> {
    if !message.is_delegation_notice()
        || message.kind != Kind::Question
        || message.from_project.is_some()
        || !message.attachments.is_empty()
    {
        return None;
    }
    let result = if let Some(links) = &message.links {
        (
            links.delegation.as_deref()?,
            links.worker_attempt?,
            Some(links.worker_launch.as_deref()?),
        )
    } else {
        let (id, rest) = message
            .text
            .strip_prefix("Delegation ")?
            .split_once(" (attempt ")?;
        (id, rest.split_once(')')?.0.parse().ok()?, None)
    };
    (valid_key(result.0) && result.1 > 0).then_some(result)
}

impl Message {
    pub fn delegation_id(&self) -> Option<&str> {
        locator(self).map(|(id, _, _)| id)
    }
}

fn review_key(id: &str, record: &Value) -> Option<String> {
    let attempt = record["attempt"].as_u64()?;
    let worker = launch(record)?;
    let outcome = record["outcome"].as_str()?;
    if !valid_key(id)
        || attempt == 0
        || !matches!(
            outcome,
            "completed" | "failed" | "lost" | "timed_out" | "cancelled_with_root"
        )
    {
        return None;
    }
    Some(digest(
        &serde_json::to_vec(&(
            id,
            attempt,
            worker.to_string(),
            record["ts"]
                .as_str()
                .or_else(|| record["reserved_at"].as_str())?,
            outcome,
            &record["outcome_root"],
            &record["exit_code"],
        ))
        .ok()?,
    ))
}

impl Mailbox {
    /// Capture only what the addressed parent actually inspected. A review
    /// can race worker finalization, so bind it even before the notice exists.
    pub fn review_delegation(&self, peer: &Peer, record: &Value) -> io::Result<()> {
        if &self.own(&peer.address, Some(&peer.harness))? != peer
            || record["schema_version"] != SCHEMA_V2
            || record["caller_fork"].as_str() != peer.fork.as_deref()
        {
            return Err(io::Error::other("review belongs to a different caller"));
        }
        let Some(key) = record["id"].as_str().and_then(|id| review_key(id, record)) else {
            return Ok(());
        };
        let path = self
            .directory_for(&peer.address)?
            .join("reviews")
            .join(format!("{key}.json"));
        if !path.try_exists()? {
            safe_io::atomic_replace_json(
                &path,
                &json!({"schema":"stateroot.delegation.review.v1","key":key,"parent":peer.address,"project":self.project_id,"at":local_store::now_rfc3339()}),
            )?;
        }
        Ok(())
    }

    pub(super) fn notice_resolution(
        &self,
        message: &Message,
        dir: &Path,
    ) -> Option<NoticeResolution> {
        let (id, number, linked) = locator(message)?;
        let saved = dir.join(format!("retirement-{}.json", message.thread));
        if let Ok(Some(cached)) = read::<NoticeResolution>(&saved) {
            if cached.message_digest == message_digest(message) {
                return Some(cached);
            }
        }
        let peer = self.registration(&message.to).ok()??;
        if peer.fork != message.from.fork {
            return None;
        }
        let caller = if peer.fork == self.fork {
            self.project.clone()
        } else {
            self.checkout(&peer).ok()?
        };
        let path = local_store::root(&caller)
            .join("delegations")
            .join(format!("{id}.json"));
        if !fs::symlink_metadata(&path).ok()?.is_file() {
            return None;
        }
        let record = read::<Value>(&path).ok()??;
        if record["schema_version"] != SCHEMA_V2
            || record["id"] != id
            || record["caller_fork"].as_str() != peer.fork.as_deref()
        {
            return None;
        }
        let current = record["attempt"].as_u64()?;
        let attempt = if number == current {
            &record
        } else {
            if number > current {
                return None;
            }
            let mut previous = record["retries"]
                .as_array()?
                .iter()
                .filter(|a| a["attempt"] == number);
            let row = previous.next()?;
            if previous.next().is_some()
                || launch(row)? == launch(&record)?
                || !matches!(
                    row["outcome"].as_str(),
                    Some("failed" | "lost" | "timed_out")
                )
            {
                return None;
            }
            row
        };
        let reason = if number < current && delegation_status::interpret(&record).is_completed() {
            NoticeReason::Superseded
        } else {
            // Launch binding can finish after a reviewed failure has already
            // moved to retry history. Its proof remains scoped to that attempt.
            let key = review_key(id, attempt)?;
            let proof = read::<Value>(&dir.join("reviews").join(format!("{key}.json"))).ok()??;
            if proof["schema"] != "stateroot.delegation.review.v1"
                || proof["key"] != key
                || proof["parent"] != peer.address
                || proof["project"] != self.project_id
            {
                return None;
            }
            NoticeReason::Reviewed
        };
        let worker = launch(attempt)?;
        if let Some(raw) = linked {
            if Uuid::parse_str(raw).ok()? != worker {
                return None;
            }
        } else {
            // Older envelopes have no launch link. A matching immutable
            // outcome root plus exact full rendering is required.
            let root = attempt["outcome_root"].as_str()?;
            if !matches!(root.len(), 40 | 64) || !root.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
        }
        let reserved = attempt[if number == current {
            "ts"
        } else {
            "reserved_at"
        }]
        .as_str()?;
        if chrono::DateTime::parse_from_rfc3339(reserved).ok()?
            > chrono::DateTime::parse_from_rfc3339(&message.sent_at).ok()?
        {
            return None;
        }
        if message.text != outcome_text(id, number, attempt["outcome"].as_str()?, attempt, &record)
        {
            return None;
        }
        Some(NoticeResolution {
            reason,
            message_digest: message_digest(message),
            delegation: id.to_owned(),
            attempt: number,
            worker_launch: worker.to_string(),
            superseded_by: (reason == NoticeReason::Superseded).then_some(current),
        })
    }

    /// Keep the message and native evidence. Never manufacture an ack. If
    /// native cleanup is still outstanding it stays visible to recovery only.
    pub fn retire_notice(&self, peer: &Peer, message: &Message, withdrawn: bool) -> io::Result<()> {
        if message.to != peer.address || !message.is_delegation_notice() {
            return Ok(());
        }
        let Some(_guard) = self.try_dispatch(message)? else {
            return Ok(());
        };
        let dir = self.directory_for(&peer.address)?;
        let _lock =
            safe_io::ResourceLock::acquire(dir.join("mail.lock")).map_err(io::Error::other)?;
        let Some(leg) = self.delivery_by_thread(peer, &message.thread)? else {
            return Ok(());
        };
        let Some(resolution) = leg.resolution else {
            return Ok(());
        };
        if leg.presented || resolution.message_digest != message_digest(message) {
            return Ok(());
        }
        let name = format!("{}.json", message.thread);
        let src = dir.join("pending").join(&name);
        if !src.try_exists()? {
            return Ok(());
        }
        let record = dir.join(format!("retirement-{name}"));
        if !record.try_exists()? {
            safe_io::atomic_replace_json(&record, &serde_json::to_value(&resolution)?)?;
        }
        if withdrawn
            || (leg.native.is_none()
                && !dir.join(format!("receiver-issued-{name}")).try_exists()?
                && !self.codex_wake_paths(message)?.1.try_exists()?)
        {
            let archive = dir.join("retired");
            fs::create_dir_all(&archive)?;
            fs::rename(src, archive.join(name))?;
        }
        Ok(())
    }
}

pub fn outcome_text(
    id: &str,
    number: u64,
    outcome: &str,
    attempt: &Value,
    record: &Value,
) -> String {
    let mut text = format!(
        "Delegation {} (attempt {}) finished with status {}.",
        id, number, outcome
    );
    if let Some(code) = attempt["exit_code"].as_i64() {
        text.push_str(&format!(" Exit code {code}."));
    }
    if let Some(root) = attempt["outcome_root"]
        .as_str()
        .filter(|root| matches!(root.len(), 40 | 64) && root.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        text.push_str(&format!(" Retained outcome root {root}."));
    } else {
        text.push_str(" No outcome root was recorded.");
    }
    // Only stored identifiers and observed outcomes cross the inbox. The
    // parent opens the existing result command for raw worker output.
    for (field, label) in [("plan_id", "Plan"), ("fork_id", "Worktree fork")] {
        if let Some(value) = record[field].as_str().filter(|v| {
            !v.is_empty()
                && v.len() <= 160
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        }) {
            text.push_str(&format!(" {label} {value}."));
        }
    }
    text.push_str(&format!(" Review the recorded outcome with `stateroot delegate status {}` before deciding how to continue.", id));
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_proven_retry_or_exact_review_retires_a_local_notice() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        local_store::init_skeleton(dir.path(), "test", "notices", "owner").unwrap();
        roots::create_root(dir.path(), "test", "base", None).unwrap();
        let mail = Mailbox::open(dir.path())?;
        let path = local_store::root(dir.path()).join("delegations/build.json");
        let first = Uuid::new_v4();
        let previous = json!({"attempt":1,"reserved_at":"2026-01-01T00:00:00Z","worker_launch":first.to_string(),"outcome":"failed","outcome_root":"a".repeat(40),"exit_code":6});
        let current = Uuid::new_v4();
        let mut row = json!({"schema_version":SCHEMA_V2,"id":"build","attempt":2,"ts":"2026-01-02T00:00:00Z","worker_launch":current.to_string(),"outcome":"failed","outcome_root":"b".repeat(40),"exit_code":1,"retries":[previous],"fork_id":"test-builder"});
        let old_text = outcome_text("build", 1, "failed", &previous, &row);
        let sender = mail.join("cursor", "regular")?;
        let mut parents = Vec::new();
        safe_io::atomic_replace_json(&path, &row)?;
        for harness in [
            "codex",
            "claude",
            "cursor",
            "dsh",
            "commandcode",
            "kimi",
            "pi",
        ] {
            let p = mail.join(harness, "lead")?;
            let old = mail.delegation_notice(&p.address, &old_text, Uuid::now_v7())?;
            let bound =
                mail.outcome_notice(&p.address, &old_text, Uuid::now_v7(), "build", 1, first)?;
            assert_eq!(
                mail.inbox(&p, 10)?.len(),
                2,
                "a newer failure does not hide the first"
            );
            parents.push((p, old, bound));
        }
        let (p, _, m) = &parents[0];
        let wrong = mail.outcome_notice(
            &p.address,
            &old_text,
            Uuid::now_v7(),
            "build",
            1,
            Uuid::new_v4(),
        )?;
        let ordinary = mail.start(
            &sender,
            &p.address,
            &old_text,
            Uuid::now_v7(),
            DeliveryMode::Followup,
            true,
        )?;
        let changed = mail.delegation_notice(
            &p.address,
            &format!("{old_text} Additional decision."),
            Uuid::now_v7(),
        )?;
        row["outcome"] = json!("completed");
        row["exit_code"] = json!(0);
        let mut ambiguous = row.clone();
        ambiguous["retries"] = json!([previous, previous]);
        safe_io::atomic_replace_json(&path, &ambiguous)?;
        assert!(mail.delivery(m)?.pending());
        let mut reused = row.clone();
        reused["retries"][0]["outcome_root"] = json!("d".repeat(40));
        safe_io::atomic_replace_json(&path, &reused)?;
        assert!(mail.delivery(m)?.pending());
        safe_io::atomic_replace_json(&path, &row)?;
        for (peer, legacy, linked) in &parents {
            for prior in [legacy, linked] {
                let d = mail.delivery(prior)?;
                assert_eq!(d.state, "superseded");
                assert!(!d.presented);
                assert!(mail.offer_thread(peer, None, &prior.thread)?.is_none());
                mail.retire_notice(peer, prior, false)?;
                assert_eq!(mail.thread(&prior.thread)?.question.message.text, old_text);
            }
        }
        for unrelated in [&wrong, &ordinary, &changed] {
            assert!(mail.delivery(unrelated)?.pending());
        }
        // Review before notification creation is a valid ordering. A different
        // parent and a later launch with the same key must not inherit it.
        mail.review_delegation(p, &row)?;
        let text = outcome_text("build", 2, "completed", &row, &row);
        let reviewed =
            mail.outcome_notice(&p.address, &text, Uuid::now_v7(), "build", 2, current)?;
        assert_eq!(mail.delivery(&reviewed)?.state, "reviewed");
        assert!(!mail.delivery(&reviewed)?.presented);
        let other = mail.outcome_notice(
            &parents[1].0.address,
            &text,
            Uuid::now_v7(),
            "build",
            2,
            current,
        )?;
        assert!(mail.delivery(&other)?.pending());
        mail.retire_notice(p, &reviewed, false)?;
        row["worker_launch"] = json!(Uuid::new_v4().to_string());
        safe_io::atomic_replace_json(&path, &row)?;
        assert_eq!(mail.delivery(&reviewed)?.state, "reviewed");
        assert_eq!(mail.delivery(m)?.state, "superseded");
        Ok(())
    }
}
