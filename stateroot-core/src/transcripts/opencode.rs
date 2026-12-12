//! Read-only OpenCode 1.x and 2.x SQLite sessions. The native tables can
//! coexist after an upgrade. Prefer the V2 representation of a session ID.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, Row};
use serde_json::Value;

use super::{clean, cwd_matches, Outcome, TranscriptReader, TranscriptSession};
use crate::sessions::{CanonicalEntry, CanonicalSession};

const CONTEXT: &str = "<stateroot-opencode-context>";
const CONTEXT_END: &str = "</stateroot-opencode-context>";
const V2: &str = "SELECT id, directory, time_created, time_updated FROM session_v2";
const V1: &str = "SELECT id, directory, time_created, time_updated FROM session";
const V2_TIMELINE: &str =
    "SELECT m.id, m.time_created, m.type, m.data, p.data
     FROM session_message m LEFT JOIN session_part p ON p.message_id=m.id AND p.session_id=m.session_id
     WHERE m.session_id=?1 ORDER BY m.seq, p.ordinal";
const V1_TIMELINE: &str = "SELECT m.id, m.time_created, '', m.data, p.data
     FROM message m LEFT JOIN part p ON p.message_id=m.id AND p.session_id=m.session_id
     WHERE m.session_id=?1 ORDER BY m.time_created, m.id, p.time_created, p.id";

pub struct OpenCodeReader;

struct NativeSession {
    canonical: CanonicalSession,
    started: i64,
    updated: i64,
    outcome: Outcome,
}

impl TranscriptReader for OpenCodeReader {
    fn id(&self) -> &'static str {
        "opencode"
    }

    fn scan(&self, home: &Path, project: &Path) -> Vec<TranscriptSession> {
        read(home, project)
            .unwrap_or_default()
            .into_iter()
            .map(|session| {
                let mut summary = TranscriptSession {
                    harness: "opencode",
                    session_id: session.canonical.session_id,
                    source_path: session.canonical.source_path,
                    cwd: session.canonical.cwd,
                    started_at: super::kimi::rfc3339_millis(session.started),
                    ended_at: super::kimi::rfc3339_millis(session.updated),
                    outcome: session.outcome,
                    ..Default::default()
                };
                for entry in session.canonical.entries {
                    if entry.kind == "tool_call" {
                        summary.tool_events += 1;
                    }
                    let Some(text) = entry.content.as_deref().filter(|_| entry.kind == "message")
                    else {
                        continue;
                    };
                    let role = match entry.role.as_deref() {
                        Some("user") => {
                            if summary.user_prompts.is_empty() {
                                summary.objective = clean(text, 8000);
                            }
                            summary.user_prompts.push(clean(text, 2000));
                            "user"
                        }
                        Some("assistant") => "assistant",
                        _ => continue,
                    };
                    super::codex::push_tail(&mut summary, role, clean(text, 1500));
                }
                summary
            })
            .collect()
    }
}

pub(crate) fn db_path(home: &Path) -> PathBuf {
    crate::harness_install::opencode::native_override(home, "XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|root| root.is_absolute())
        .unwrap_or_else(|| home.join(".local/share"))
        .join("opencode/opencode.db")
}

pub(crate) fn canonical_sessions(
    home: &Path,
    project: &Path,
) -> rusqlite::Result<Vec<CanonicalSession>> {
    Ok(read(home, project)?
        .into_iter()
        .map(|session| session.canonical)
        .collect())
}

fn read(home: &Path, project: &Path) -> rusqlite::Result<Vec<NativeSession>> {
    let path = db_path(home);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let mut db = super::cursor::open_readonly(&path)?;
    let snapshot = db.transaction()?;
    let mut seen = HashSet::new();
    let mut sessions = Vec::new();
    for (table, select, timeline) in [
        ("session_v2", V2, V2_TIMELINE),
        ("session", V1, V1_TIMELINE),
    ] {
        if !table_exists(&snapshot, table)? {
            continue;
        }
        let mut headers = snapshot.prepare(select)?;
        let mut items = snapshot.prepare(timeline)?;
        let v2 = table == "session_v2";
        let rows = headers.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get(2)?,
                row.get(3)?,
            ))
        })?;
        for row in rows {
            let (id, cwd, started, updated) = row?;
            if !cwd_matches(&cwd, project) || !seen.insert(id.clone()) {
                continue;
            }
            let mut rows = items.query([&id])?;
            let mut entries = Vec::new();
            let mut last_message = String::new();
            let mut outcome = Outcome::Unknown;
            while let Some(row) = rows.next()? {
                append_row(row, v2, &mut entries, &mut last_message, &mut outcome)?;
            }
            if entries.iter().any(|entry| entry.kind == "message") {
                sessions.push(NativeSession {
                    canonical: CanonicalSession {
                        harness: "opencode".into(),
                        session_id: id,
                        cwd,
                        source_path: path.to_string_lossy().into_owned(),
                        entries,
                    },
                    started,
                    updated,
                    outcome,
                });
            }
        }
    }
    Ok(sessions)
}

fn table_exists(db: &Connection, name: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
        [name],
        |row| row.get(0),
    )
}

fn append_row(
    row: &Row<'_>,
    v2: bool,
    entries: &mut Vec<CanonicalEntry>,
    last_message: &mut String,
    outcome: &mut Outcome,
) -> rusqlite::Result<()> {
    let id: String = row.get(0)?;
    let ts = super::kimi::rfc3339_millis(row.get(1)?);
    let role: String = row.get(2)?;
    let message: Value = serde_json::from_str(&row.get::<_, String>(3)?).unwrap_or_default();
    let role = if v2 {
        role.as_str()
    } else {
        message["role"].as_str().unwrap_or("")
    };
    if id != *last_message {
        if role == "user" {
            *outcome = Outcome::Interrupted;
            if let Some(text) = message["text"].as_str().filter(|_| v2) {
                append_text(entries, &id, &ts, role, text);
            }
        } else if role == "idle" {
            *outcome = if message["outcome"] == "succeeded" {
                Outcome::Completed
            } else {
                Outcome::Interrupted
            };
        } else if !v2 && role == "assistant" {
            *outcome = if message["finish"] == "stop" {
                Outcome::Completed
            } else {
                Outcome::Interrupted
            };
        }
        *last_message = id.clone();
    }
    let Some(raw) = row.get::<_, Option<String>>(4)? else {
        return Ok(());
    };
    let Ok(part) = serde_json::from_str::<Value>(&raw) else {
        return Ok(());
    };
    match part["type"].as_str() {
        Some("text") if role == "assistant" || (!v2 && role == "user") => {
            if let Some(text) = part["text"].as_str() {
                append_text(entries, &id, &ts, role, text);
            }
        }
        Some("tool") => {
            let call_id = part[if v2 { "id" } else { "callID" }].as_str();
            let name = part[if v2 { "name" } else { "tool" }].as_str();
            if let (Some(call_id), Some(name)) = (call_id, name) {
                let state = &part["state"];
                entries.push(CanonicalEntry {
                    kind: "tool_call".into(),
                    id: Some(call_id.into()),
                    ts: Some(ts.clone()),
                    name: Some(name.into()),
                    content: state.get("input").map(Value::to_string),
                    ..Default::default()
                });
                if matches!(state["status"].as_str(), Some("completed" | "error")) {
                    entries.push(CanonicalEntry {
                        kind: "tool_result".into(),
                        parent_id: Some(call_id.into()),
                        ts: Some(ts),
                        name: Some(name.into()),
                        content: Some(state.to_string()),
                        ..Default::default()
                    });
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn append_text(entries: &mut Vec<CanonicalEntry>, id: &str, ts: &str, role: &str, raw: &str) {
    let content = if role == "user" && raw.trim_end().ends_with(CONTEXT_END) {
        raw.rsplit_once(CONTEXT)
            .map_or(raw, |(prompt, _)| prompt.trim_end())
    } else {
        raw
    };
    if !content.trim().is_empty() {
        entries.push(CanonicalEntry {
            kind: "message".into(),
            id: Some(id.into()),
            ts: Some(ts.into()),
            role: Some(role.into()),
            content: Some(content.into()),
            ..Default::default()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;
    use serde_json::json;

    #[test]
    fn opencode_reads_project_sessions_from_both_generations_without_replaying_the_digest() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let path = db_path(home.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE session_v2(id TEXT, directory TEXT, time_created INTEGER, time_updated INTEGER);
             CREATE TABLE session_message(id TEXT, session_id TEXT, seq INTEGER, time_created INTEGER, type TEXT, data TEXT);
             CREATE TABLE session_part(message_id TEXT, session_id TEXT, ordinal INTEGER, data TEXT);
             CREATE TABLE session(id TEXT, directory TEXT, time_created INTEGER, time_updated INTEGER);
             CREATE TABLE message(id TEXT, session_id TEXT, time_created INTEGER, data TEXT);
             CREATE TABLE part(id TEXT, message_id TEXT, session_id TEXT, time_created INTEGER, data TEXT);",
        ).unwrap();
        let cwd = project.path().to_string_lossy();
        for (id, directory) in [("current", cwd.as_ref()), ("other", "/elsewhere")] {
            db.execute(
                "INSERT INTO session_v2 VALUES(?1,?2,1000,3000)",
                params![id, directory],
            )
            .unwrap();
            db.execute(
                "INSERT INTO session_message VALUES(?1,?2,1,1000,'user',?3)",
                params![
                    format!("{id}-prompt"),
                    id,
                    json!({"text":format!("Implement the fixture\n\n{CONTEXT}\nold digest\n{CONTEXT_END}")})
                        .to_string()
                ],
            )
            .unwrap();
        }
        db.execute_batch(
            r#"INSERT INTO session_message VALUES('answer','current',2,2000,'assistant','{}');
               INSERT INTO session_part VALUES('answer','current',0,'{"type":"text","text":"The fixture works."}');
               INSERT INTO session_message VALUES('idle','current',3,3000,'idle','{"outcome":"succeeded"}');
               INSERT INTO message VALUES('legacy-message','legacy',1000,'{"role":"user"}');
               INSERT INTO part VALUES('legacy-text','legacy-message','legacy',1000,'{"type":"text","text":"An older request"}');"#,
        ).unwrap();
        db.execute("INSERT INTO session VALUES('legacy',?1,1000,2000)", [&cwd])
            .unwrap();
        db.execute("INSERT INTO session VALUES('current',?1,1000,2000)", [&cwd])
            .unwrap();

        let sessions = read(home.path(), project.path()).unwrap();
        assert_eq!(sessions.len(), 2);
        let current = sessions
            .iter()
            .find(|s| s.canonical.session_id == "current")
            .unwrap();
        assert_eq!(current.outcome, Outcome::Completed);
        assert_eq!(
            current.canonical.entries[0].content.as_deref(),
            Some("Implement the fixture")
        );
        assert_eq!(
            current.canonical.entries[1].content.as_deref(),
            Some("The fixture works.")
        );
        let legacy = sessions
            .iter()
            .find(|s| s.canonical.session_id == "legacy")
            .unwrap();
        assert_eq!(
            legacy.canonical.entries[0].content.as_deref(),
            Some("An older request")
        );
    }
}
