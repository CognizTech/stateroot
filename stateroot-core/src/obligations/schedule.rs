//! Timed execution is an explicit extension of an obligation. Its definition
//! and run history federate. A local binding authorizes the service to act.
use super::*;
use chrono::{DateTime, SecondsFormat, Utc};
use chrono_tz::Tz;
use croner::Cron;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Timing {
    Once,
    Every {
        seconds: u64,
    },
    Cron {
        expression: String,
        timezone: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schedule {
    pub timing: Timing,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Original absolute or relative start for operation-id replay checks.
    pub start: Option<String>,
    pub peer: Option<String>,
    pub fork: Option<String>,
    pub fresh: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub id: String,
    pub due: String,
    pub state: String,
    pub thread: Option<String>,
    pub recipient: Option<String>,
    pub launch: Option<String>,
    pub detail: Option<String>,
    pub evidence: Option<String>,
}

impl Schedule {
    pub fn describe(&self) -> String {
        let when = match &self.timing {
            Timing::Once => "once".into(),
            Timing::Every { seconds } => format!("every {seconds}s"),
            Timing::Cron {
                expression,
                timezone,
            } => format!("{expression} ({timezone})"),
        };
        let target = match &self.peer {
            Some(address) => format!("peer {address}"),
            None if self.fresh => "new session each time".into(),
            None => "dedicated session".into(),
        };
        format!(
            "{when} · {target} · {}",
            self.fork.as_deref().unwrap_or("trunk")
        )
    }

    pub fn repeats(&self) -> bool {
        !matches!(self.timing, Timing::Once)
    }

    pub fn first(&self, now: &str) -> Result<String, String> {
        if let Some(start) = &self.start {
            if let Some(relative) = start.strip_prefix('+') {
                return in_duration(now, parse_duration_secs(relative)?);
            }
            return normalize_rfc3339(start);
        }
        self.next(now, now)?
            .ok_or_else(|| "supply --due or --in for a one-time task".into())
    }

    /// Collapse downtime to one catch-up and retain the original phase.
    pub fn next(&self, due: &str, now: &str) -> Result<Option<String>, String> {
        let parse = |s: &str| s.parse::<DateTime<Utc>>().map_err(|e| e.to_string());
        let next = match &self.timing {
            Timing::Once => return Ok(None),
            Timing::Every { seconds } => {
                let elapsed = (parse(now)? - parse(due)?).num_seconds().max(0) as u64;
                let count = elapsed
                    .checked_div(*seconds)
                    .ok_or("interval must be positive")?
                    + 1;
                in_duration(due, count.checked_mul(*seconds).ok_or("interval overflow")?)?
            }
            Timing::Cron {
                expression,
                timezone,
            } => {
                if expression.split_whitespace().count() != 5 {
                    return Err(
                        "use a five-field cron expression (minute hour day month weekday)".into(),
                    );
                }
                let zone = timezone
                    .parse::<Tz>()
                    .map_err(|_| format!("unknown IANA time zone {timezone}"))?;
                let cron = expression.parse::<Cron>().map_err(|e| e.to_string())?;
                cron.find_next_occurrence(&parse(now)?.with_timezone(&zone), false)
                    .map_err(|e| e.to_string())?
                    .with_timezone(&Utc)
                    .to_rfc3339_opts(SecondsFormat::Secs, true)
            }
        };
        Ok(Some(next))
    }
}

// Only the local installation that created this exact request may dispatch it.
// Neither a copied project nor a merged or edited obligation grants execution.
fn binding(project: &Path, config: &Path, o: &Obligation) -> Result<PathBuf, String> {
    let id = Uuid::parse_str(&o.id).map_err(|e| e.to_string())?;
    let manifest = local_store::read_manifest(project)
        .map_err(|e| e.to_string())?
        .ok_or("missing project identity")?;
    let key = serde_json::to_vec(&(
        crate::path_identity::equivalent_project_key(project),
        &manifest["project_id"],
        id.to_string(),
        &o.created_by,
        &o.created_at,
        &o.task,
        &o.assign,
        &o.plan_id,
        &o.schedule,
    ))
    .map_err(|e| e.to_string())?;
    Ok(config
        .join("schedules")
        .join(blake3::hash(&key).to_hex().as_str()))
}

#[derive(Serialize, Deserialize)]
struct Binding {
    due: String,
    // If the service exits between writing the local cursor and the shared
    // record, the original reserved request remains recoverable.
    previous: Option<String>,
    search: Vec<PathBuf>,
}

impl Binding {
    fn write(&self, project: &Path, config: &Path, o: &Obligation) -> Result<(), String> {
        let path = binding(project, config, o)?;
        safe_io::atomic_replace_json(
            &path,
            &serde_json::to_value(self).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())
    }

    fn read(project: &Path, config: &Path, o: &Obligation) -> Result<Self, String> {
        let bytes = std::fs::read(binding(project, config, o)?).map_err(|e| e.to_string())?;
        let cursor: Self = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        let due = o.due_at.as_deref().ok_or("missing scheduled instant")?;
        let recovering = o.last_run.as_ref().is_some_and(|run| {
            run.state == "dispatching"
                && run.due == due
                && cursor.previous.as_ref() == Some(&run.id)
        });
        if cursor.due != due && !recovering {
            return Err("schedule binding changed".into());
        }
        Ok(cursor)
    }
}

pub fn arm(project: &Path, config: &Path, o: &Obligation) -> Result<(), String> {
    // Service managers frequently omit user bin directories. Keep absolute
    // search paths local to this installation, never in the shared request.
    let search = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .filter(|p| p.is_absolute())
        .collect();
    Binding {
        due: o.due_at.clone().ok_or("missing scheduled instant")?,
        previous: None,
        search,
    }
    .write(project, config, o)
}

pub fn armed(project: &Path, config: &Path, o: &Obligation) -> bool {
    Binding::read(project, config, o).is_ok()
}

pub fn search_path(
    project: &Path,
    config: &Path,
    o: &Obligation,
) -> Result<std::ffi::OsString, String> {
    let binding = Binding::read(project, config, o)?;
    std::env::join_paths(binding.search).map_err(|e| e.to_string())
}

fn record(project: &Path, o: &Obligation, kind: &str) -> Result<(), String> {
    let run = o.last_run.as_ref().ok_or("missing scheduled occurrence")?;
    write_definition(project, o)?;
    append_event(
        project,
        &ObligationEvent {
            schema_version: SCHEMA_OBLIGATION_EVENT_V1.into(),
            id: Uuid::now_v7().to_string(),
            obligation_id: o.id.clone(),
            kind: kind.into(),
            at: now_rfc3339(),
            actor: "stateroot".into(),
            operation_id: format!("schedule:{}:{kind}:{}", run.id, run.state),
            evidence: None,
            reason: run.detail.clone(),
            until: o.due_at.clone(),
            run: Some(run.clone()),
        },
    )
}

/// Reserve under the same lock as snooze/cancel. Replay after interruption
/// uses exactly the same mailbox request, even across process restarts.
pub fn reserve(
    project: &Path,
    config: &Path,
    id: &str,
    now: &str,
    recipient: Option<String>,
    launch: Option<String>,
) -> Result<Option<Obligation>, String> {
    let _guard = write_guard(project)?;
    let mut o = load(project, id).ok_or("schedule no longer exists")?;
    if o.schedule.is_none() || !o.due(now) || !armed(project, config, &o) {
        return Ok(None);
    }
    let due = o.due_at.clone().ok_or("missing due instant")?;
    // Keep retry identity stable even if an old copy of the shared file returns.
    let digest = blake3::hash(format!("{}@{due}", o.id).as_bytes());
    let request = Uuid::from_slice(&digest.as_bytes()[..16]).map_err(|e| e.to_string())?;
    if let Some(run) = &o.last_run {
        if run.due == due {
            if run.id != request.to_string() {
                return Err("invalid scheduled run identity".into());
            }
            return Ok((run.state == "dispatching").then_some(o));
        }
    }
    o.last_run = Some(Run {
        id: request.to_string(),
        due,
        state: "dispatching".into(),
        thread: None,
        recipient,
        launch,
        detail: None,
        evidence: None,
    });
    record(project, &o, "reserved")?;
    Ok(Some(o))
}

/// An admission or a presentation is never completion evidence. The task's
/// lifecycle is independently controlled by the agent/user.
pub fn update(
    project: &Path,
    config: &Path,
    id: &str,
    mut run: Run,
    now: &str,
) -> Result<(), String> {
    let _guard = write_guard(project)?;
    let mut o = load(project, id).ok_or("schedule no longer exists")?;
    let prior = o
        .last_run
        .as_ref()
        .filter(|r| r.id == run.id)
        .ok_or("superseded occurrence")?;
    run.evidence = prior.evidence.clone();
    if prior == &run {
        return Ok(());
    }
    let mut cursor = Binding::read(project, config, &o)?;
    let first = prior.state == "dispatching";
    if first && !o.state().is_terminal() {
        let schedule = o.schedule.as_ref().ok_or("missing schedule")?;
        if let Some(next) = schedule.next(&run.due, now)? {
            cursor.previous = Some(run.id.clone());
            cursor.due = next.clone();
            cursor.write(project, config, &o)?;
            o.due_at = Some(next);
        }
    }
    o.last_run = Some(run);
    record(project, &o, "delivery")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn calendar_tracks_dst_and_intervals_keep_phase_after_outages() {
        let mut s = Schedule {
            start: None,
            peer: None,
            fork: None,
            source: None,
            fresh: false,
            timing: Timing::Cron {
                expression: "0 9 * * MON-FRI".into(),
                timezone: "America/New_York".into(),
            },
        };
        assert_eq!(
            s.first("2026-03-06T14:00:00Z").unwrap(),
            "2026-03-09T13:00:00Z"
        );
        assert_eq!(
            s.first("2026-10-30T13:00:00Z").unwrap(),
            "2026-11-02T14:00:00Z"
        );
        s.timing = Timing::Every { seconds: 3600 };
        assert_eq!(
            s.next("2026-03-01T11:17:00Z", "2026-03-03T13:23:10Z")
                .unwrap()
                .unwrap(),
            "2026-03-03T14:17:00Z"
        );
        assert!(in_duration("2026-01-01T00:00:00Z", u64::MAX).is_err());
    }
}
