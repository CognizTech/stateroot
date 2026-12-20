//! Disposable, host-local acceleration of per-segment capture. All accesses
//! are under the segment lock. The append-only JSONL remains authoritative.
use super::*;
use rusqlite::{params, Connection, OptionalExtension};
use std::fs::{self, File, Metadata};
use std::io::{self, BufRead, BufReader};

const INDEX_AFTER: u64 = 64 * 1024;

#[derive(Default, Serialize, Deserialize)]
pub(super) struct History {
    pub lines: usize,
    pub torn: bool,
    pub frontier: SessionFrontier,
}

#[derive(Default)]
pub(super) struct Prior {
    pub exact: Option<String>,
    pub first: Option<String>,
}

struct Entry {
    key: String,
    digest: String,
    id: String,
}

fn key(lineage: &str, event: &str, field: &str, value: &str) -> String {
    sha256_hex(&serde_json::to_string(&(lineage, event, field, value)).expect("string tuple"))
}

fn digest(text: Option<&str>, source: Option<&str>) -> String {
    sha256_hex(&serde_json::to_string(&(text, source)).expect("digest tuple"))
}

impl Entry {
    fn from_row(row: &Value) -> Option<Self> {
        if row.pointer("/capture/status").and_then(Value::as_str) == Some("replay") {
            return None;
        }
        let identity = row.get("event_identity")?;
        Some(Self {
            key: key(
                row.get("lineage")?.as_str()?,
                row.get("event")?.as_str()?,
                identity.get("field")?.as_str()?,
                identity.get("value")?.as_str()?,
            ),
            digest: digest(
                row.get("text_digest").and_then(Value::as_str),
                row.pointer("/source/digest").and_then(Value::as_str),
            ),
            id: row
                .get("capture_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .into(),
        })
    }

    fn insert(&self, db: &Connection, line: usize) -> rusqlite::Result<()> {
        db.prepare_cached("INSERT INTO events VALUES (?1,?2,?3,?4)")?
            .execute(params![self.key, line, self.digest, self.id])?;
        Ok(())
    }
}

fn stamp(meta: &Metadata) -> Option<String> {
    let modified = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    #[cfg(unix)]
    let identity = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
    };
    #[cfg(not(unix))]
    let identity = meta.created().ok()?;
    Some(format!("{}:{modified}:{identity:?}", meta.len()))
}

fn open(project: &Path, file: &str) -> Option<Connection> {
    // Keep Windows and WSL SQLite journals separate. Unlike lock ownership,
    // this cache survives reboot and is always checked against source metadata.
    let host = std::env::consts::OS;
    let local = local_store::root(project).join("local");
    let dir = local.join("capture-index");
    for path in [&local, &dir] {
        if !path.exists() {
            let _ = fs::create_dir(path);
        }
        if !fs::symlink_metadata(path).ok()?.is_dir() {
            return None;
        }
    }
    let path = dir.join(format!(
        "{}.sqlite",
        sha256_hex(&format!("v1:{host}:{file}"))
    ));
    if fs::symlink_metadata(&path).is_ok_and(|m| !m.is_file()) {
        return None;
    }
    let db = Connection::open(path).ok()?;
    db.busy_timeout(std::time::Duration::ZERO).ok()?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS head (id INTEGER PRIMARY KEY, stamp TEXT, state TEXT);
         CREATE TABLE IF NOT EXISTS events (key TEXT, line INTEGER, digest TEXT, id TEXT,
           PRIMARY KEY(key,line)) WITHOUT ROWID;
         BEGIN IMMEDIATE;",
    )
    .ok()?;
    Some(db)
}

pub(super) struct Index {
    db: Option<Connection>,
    len: u64,
    probe: Option<Entry>,
    pub history: History,
    pub prior: Prior,
}

impl Index {
    pub fn read(
        project: &Path,
        segment: &Path,
        file: &str,
        req: &CaptureRequest,
        lineage: &str,
        text: &str,
        source: Option<&str>,
    ) -> io::Result<Self> {
        let mut index = Self {
            db: None,
            len: 0,
            probe: req.event_identity.as_ref().map(|(field, value)| Entry {
                key: key(lineage, &req.event, field, value),
                digest: digest(Some(text), source),
                id: String::new(),
            }),
            history: History {
                frontier: SessionFrontier::new(file),
                ..History::default()
            },
            prior: Prior::default(),
        };
        // Open the source even on a hit. Only NotFound means empty history.
        let input = match File::open(segment) {
            Ok(input) => input,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(index),
            Err(e) => return Err(e),
        };
        let meta = input.metadata()?;
        index.len = meta.len();
        if meta.is_file() && meta.len() >= INDEX_AFTER {
            if let (Some(db), Some(current)) = (open(project, file), stamp(&meta)) {
                if let Some((history, prior)) = index.lookup(&db, &current) {
                    index.db = Some(db);
                    index.history = history;
                    index.prior = prior;
                    return Ok(index);
                }
                if db
                    .execute_batch("DELETE FROM events; DELETE FROM head;")
                    .is_ok()
                {
                    index.db = Some(db);
                }
            }
        }
        // Missing/stale index, old writer, restore or interrupted append.
        // Stream even on the fallback path. Invalid UTF-8 still fails capture.
        let mut reader = BufReader::new(input);
        let mut line = String::new();
        while reader.read_line(&mut line)? != 0 {
            index.history.lines += 1;
            index.history.torn = !line.ends_with('\n');
            if let Ok(row) = serde_json::from_str::<Value>(&line) {
                index.history.frontier.observe(&row);
                if let Some(entry) = Entry::from_row(&row) {
                    if let Some(probe) = index.probe.as_ref().filter(|p| p.key == entry.key) {
                        index.prior.first.get_or_insert_with(|| entry.id.clone());
                        if probe.digest == entry.digest {
                            index.prior.exact.get_or_insert_with(|| entry.id.clone());
                        }
                    }
                    if index
                        .db
                        .as_ref()
                        .is_some_and(|db| entry.insert(db, index.history.lines).is_err())
                    {
                        index.db = None;
                    }
                }
            }
            line.clear();
        }
        Ok(index)
    }

    fn lookup(&self, db: &Connection, stamp: &str) -> Option<(History, Prior)> {
        let json: String = db
            .query_row(
                "SELECT state FROM head WHERE id=1 AND stamp=?1",
                [stamp],
                |r| r.get(0),
            )
            .ok()?;
        let history: History = serde_json::from_str(&json).ok()?;
        if history.frontier.segment != self.history.frontier.segment
            || history.frontier.schema != FRONTIER_SCHEMA_V1
            || history.lines == 0
            || history.frontier.records > history.lines as u64
            || history.torn
        {
            return None;
        }
        let mut prior = Prior::default();
        if let Some(probe) = &self.probe {
            let hit: Option<(String,bool)> = db.query_row(
                "SELECT id,digest=?2 AS exact FROM events WHERE key=?1 ORDER BY exact DESC,line LIMIT 1",
                params![probe.key, probe.digest], |r| Ok((r.get(0)?,r.get(1)?))).optional().ok()?;
            match hit {
                Some((id, true)) => prior.exact = Some(id),
                Some((id, false)) => prior.first = Some(id),
                None => {}
            }
        }
        Some((history, prior))
    }

    // Commit the new stamp and identity together, only after JSONL sync.
    // Any failure leaves a miss on the next hook, never a failed capture.
    pub fn finish(
        mut self,
        segment: &Path,
        appended: &ObservationRecord,
        bytes: usize,
    ) -> SessionFrontier {
        let h = &mut self.history;
        h.frontier.advance(
            &appended.schema,
            &appended.capture.status,
            Some(&appended.capture_id),
            Some(&appended.ts),
            appended.runtime.as_deref(),
        );
        self.len += bytes as u64 + u64::from(h.torn);
        h.torn = false;
        h.lines += 1;
        let _ = self.commit(segment, appended);
        self.history.frontier
    }

    fn commit(&mut self, segment: &Path, appended: &ObservationRecord) -> Option<()> {
        let db = self.db.take()?;
        let meta = fs::metadata(segment).ok()?;
        if meta.len() != self.len {
            return None;
        }
        if let Some(mut entry) = self
            .probe
            .take()
            .filter(|_| appended.capture.status != "replay")
        {
            entry.id.clone_from(&appended.capture_id);
            entry.insert(&db, self.history.lines).ok()?;
        }
        db.execute(
            "INSERT OR REPLACE INTO head VALUES (1,?1,?2)",
            params![stamp(&meta)?, serde_json::to_string(&self.history).ok()?],
        )
        .ok()?;
        db.execute_batch("COMMIT").ok()
    }
}
