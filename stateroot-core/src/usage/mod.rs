//! Local usage intelligence — project-scoped, on-demand, privacy-preserving.
//!
//! Reads eligible native Codex usage events, canonical session headers,
//! delegation records and peer receipts. Reports never include prompts,
//! credentials, raw filesystem paths or transcript text. Unknown and partial
//! coverage stay labeled; missing counters are omitted rather than zeroed.

mod codex;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::time::Instant;

use serde::Serialize;
use serde_json::Value;

use crate::delegation_status::{self, DelegationEntry};
use crate::harness_install;
use crate::local_store;
use crate::peers::Mailbox;
use crate::sessions;

pub const SCHEMA: &str = "stateroot.usage.v1";
const DEFAULT_LIMIT: usize = 50;
const MAX_LIMIT: usize = 200;
const MAX_CANONICAL: usize = 256;
const MAX_MAIL: usize = 4096;
const MAX_PEERS: usize = 256;

/// Filters and optional explicit token rates (currency units per million tokens).
#[derive(Debug, Clone, Default)]
pub struct UsageQuery {
    pub harness: Option<String>,
    pub session: Option<String>,
    pub plan: Option<String>,
    pub delegation: Option<String>,
    pub exchange: Option<String>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    pub input_rate: Option<f64>,
    pub cached_input_rate: Option<f64>,
    pub output_rate: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct TokenCounts {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_input: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_input: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uncached_input: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<u64>,
}

impl TokenCounts {
    pub(crate) fn add_assign(&mut self, other: &TokenCounts) {
        self.raw_input = add_opt(self.raw_input, other.raw_input);
        self.cached_input = add_opt(self.cached_input, other.cached_input);
        self.uncached_input = add_opt(self.uncached_input, other.uncached_input);
        self.output = add_opt(self.output, other.output);
    }

    fn any(&self) -> bool {
        self.raw_input.is_some()
            || self.cached_input.is_some()
            || self.uncached_input.is_some()
            || self.output.is_some()
    }
}

fn add_opt(left: Option<u64>, right: Option<u64>) -> Option<u64> {
    match (left, right) {
        (Some(a), Some(b)) => Some(a.saturating_add(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Coverage {
    pub state: String,
    pub tokens: String,
    pub turns: String,
    pub coordination: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TurnCounts {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub human: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unknown: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_calls: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CoordinationCounts {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub messages: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wake_requests: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_acceptances: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub presentations: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionRow {
    pub harness: String,
    pub session: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<TokenCounts>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_coverage: Option<String>,
    pub turns: TurnCounts,
}

#[derive(Debug, Clone, Serialize)]
pub struct GroupRow {
    pub key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<TokenCounts>,
    pub sessions: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct PriceEstimate {
    pub currency_units: f64,
    pub basis: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Page {
    pub offset: usize,
    pub limit: usize,
    pub total: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct UsageReport {
    pub schema: String,
    pub project_id: String,
    pub coverage: Coverage,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<TokenCounts>,
    pub turns: TurnCounts,
    pub coordination: CoordinationCounts,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price: Option<PriceEstimate>,
    pub sessions: Vec<SessionRow>,
    pub groups: Groups,
    pub page: Page,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Groups {
    pub harness: Vec<GroupRow>,
    pub session: Vec<GroupRow>,
    pub plan: Vec<GroupRow>,
    pub delegation: Vec<GroupRow>,
    pub exchange: Vec<GroupRow>,
}

/// Collect a usage report for `project` from the isolated or native home.
pub fn collect(project: &Path, home: &Path, query: &UsageQuery) -> Result<UsageReport, String> {
    let started = Instant::now();
    let manifest = local_store::read_manifest(project)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "usage requires an initialized project".to_string())?;
    let project_id = manifest["project_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing project identity".to_string())?
        .to_string();

    let mut notes = Vec::new();
    let mut sessions_map: BTreeMap<(String, String), SessionAcc> = BTreeMap::new();

    let (codex_sessions, codex_notes) = codex::read_project(home, project);
    notes.extend(codex_notes);
    let mut tokens_state = if codex_sessions.iter().any(|s| s.tokens.any()) {
        "observed"
    } else if codex_sessions.is_empty() {
        "unavailable"
    } else {
        "partial"
    };
    for session in &codex_sessions {
        sessions_map.insert(
            (session.harness.clone(), session.session.clone()),
            SessionAcc::from_codex(session),
        );
        if session.partial {
            tokens_state = "partial";
        }
        if session.cache_error {
            notes.push(format!(
                "cache accounting error in session {}",
                session.session
            ));
            tokens_state = "partial";
        }
    }

    for header in canonical_headers(project, &mut notes) {
        let key = (header.harness.clone(), header.session.clone());
        sessions_map.entry(key).or_insert_with(|| SessionAcc {
            harness: header.harness,
            session: header.session,
            tokens: None,
            token_coverage: "unsupported".into(),
            turns: TurnCounts {
                human: None,
                peer: None,
                unknown: None,
                model_calls: None,
            },
            exchanges: BTreeSet::new(),
            turns_detail: Vec::new(),
        });
    }

    let coordination = read_coordination(project, query, &mut notes);
    let delegations = read_delegations(project, &mut notes);

    let mut rows: Vec<SessionAcc> = sessions_map.into_values().collect();
    if rows
        .iter()
        .any(|row| row.turns_detail.iter().any(|turn| turn.shared_exchanges()))
    {
        notes.push(
            "tokens from turns with several distinct delivery identities are non-attributable; shares are not guessed"
                .into(),
        );
    }
    rows.retain(|row| matches_filters(row, query, &delegations, &coordination));
    let attribution_filter =
        query.plan.is_some() || query.delegation.is_some() || query.exchange.is_some();
    if attribution_filter {
        for row in &mut rows {
            project_attribution(row, query, &delegations, &coordination, &mut notes);
        }
    }
    if attribution_filter && rows.is_empty() {
        notes.push(
            "filter has no independently attributable sessions; token totals stay unavailable"
                .into(),
        );
        tokens_state = "unavailable";
    } else if attribution_filter {
        tokens_state = if rows
            .iter()
            .any(|r| r.tokens.as_ref().is_some_and(TokenCounts::any))
        {
            if rows.iter().any(|r| r.token_coverage == "partial") {
                "partial"
            } else {
                "observed"
            }
        } else {
            "unavailable"
        };
    }

    let mut token_total = TokenCounts::default();
    let mut turns = TurnCounts {
        human: None,
        peer: None,
        unknown: None,
        model_calls: None,
    };
    let mut any_tokens = false;
    for row in &rows {
        if let Some(tokens) = &row.tokens {
            token_total.add_assign(tokens);
            any_tokens = true;
        }
        add_turn(&mut turns.human, row.turns.human);
        add_turn(&mut turns.peer, row.turns.peer);
        add_turn(&mut turns.unknown, row.turns.unknown);
        add_turn(&mut turns.model_calls, row.turns.model_calls);
    }
    if !any_tokens {
        turns.model_calls = if rows.iter().any(|r| r.token_coverage == "unsupported") {
            None
        } else {
            turns.model_calls
        };
    }

    let groups = build_groups(&rows, &delegations, &coordination, query);
    let total = rows.len();
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let offset = query.offset.unwrap_or(0);
    let page_rows: Vec<SessionRow> = rows
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(SessionAcc::into_row)
        .collect();

    let coverage_state = if notes.iter().any(|n| {
        n.contains("budget")
            || n.contains("truncated")
            || n.contains("partial")
            || n.contains("unreadable")
            || n.contains("cache accounting")
    }) {
        "partial"
    } else {
        "complete"
    };

    let tokens = if any_tokens {
        Some(token_total.clone())
    } else {
        None
    };
    let price = price_from_rates(tokens.as_ref(), query);

    Ok(UsageReport {
        schema: SCHEMA.into(),
        project_id,
        coverage: Coverage {
            state: coverage_state.into(),
            tokens: tokens_state.into(),
            turns: if rows_have_turns(&page_rows) || total > 0 {
                "observed".into()
            } else {
                "unavailable".into()
            },
            coordination: coordination.coverage,
            notes,
        },
        tokens,
        turns,
        coordination: coordination.counts,
        price,
        sessions: page_rows,
        groups,
        page: Page {
            offset,
            limit,
            total,
        },
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

fn rows_have_turns(rows: &[SessionRow]) -> bool {
    rows.iter()
        .any(|r| r.turns.human.is_some() || r.turns.peer.is_some() || r.turns.unknown.is_some())
}

fn add_turn(slot: &mut Option<u64>, value: Option<u64>) {
    if let Some(v) = value {
        *slot = Some(slot.unwrap_or(0).saturating_add(v));
    }
}

fn price_from_rates(tokens: Option<&TokenCounts>, query: &UsageQuery) -> Option<PriceEstimate> {
    let tokens = tokens?;
    let input_rate = query.input_rate?;
    let output_rate = query.output_rate?;
    if !(input_rate.is_finite()
        && output_rate.is_finite()
        && input_rate >= 0.0
        && output_rate >= 0.0)
    {
        return None;
    }
    let cached_rate = query.cached_input_rate.unwrap_or(input_rate);
    if !cached_rate.is_finite() || cached_rate < 0.0 {
        return None;
    }
    let uncached = tokens.uncached_input.or(tokens.raw_input)?;
    let cached = tokens.cached_input?;
    let output = tokens.output?;
    let units = (uncached as f64) * input_rate / 1_000_000.0
        + (cached as f64) * cached_rate / 1_000_000.0
        + (output as f64) * output_rate / 1_000_000.0;
    Some(PriceEstimate {
        currency_units: units,
        basis: "explicit rates per million tokens".into(),
    })
}

struct SessionAcc {
    harness: String,
    session: String,
    tokens: Option<TokenCounts>,
    token_coverage: String,
    turns: TurnCounts,
    exchanges: BTreeSet<String>,
    turns_detail: Vec<codex::TurnSlice>,
}

impl SessionAcc {
    fn from_codex(session: &codex::CodexSessionUsage) -> Self {
        Self {
            harness: session.harness.clone(),
            session: session.session.clone(),
            tokens: if session.tokens.any() {
                Some(session.tokens.clone())
            } else {
                None
            },
            token_coverage: if session.tokens.any() {
                if session.partial {
                    "partial".into()
                } else {
                    "observed".into()
                }
            } else {
                "unavailable".into()
            },
            turns: TurnCounts {
                human: Some(session.human_turns),
                peer: Some(session.peer_turns),
                unknown: Some(session.unknown_turns),
                model_calls: Some(session.model_calls),
            },
            exchanges: session.exchanges.clone(),
            turns_detail: session.turns.clone(),
        }
    }

    fn into_row(self) -> SessionRow {
        SessionRow {
            harness: self.harness,
            session: self.session,
            tokens: self.tokens,
            token_coverage: Some(self.token_coverage),
            turns: self.turns,
        }
    }
}

struct CanonicalHeader {
    harness: String,
    session: String,
}

fn canonical_headers(project: &Path, notes: &mut Vec<String>) -> Vec<CanonicalHeader> {
    let dir = sessions::store_dir(project);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        if out.len() >= MAX_CANONICAL {
            notes
                .push("canonical session listing hit the bound; remaining sessions omitted".into());
            break;
        }
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let Ok(file) = fs::File::open(&path) else {
            notes.push("unreadable canonical session header omitted".into());
            continue;
        };
        let mut line = String::new();
        if BufReader::new(file).read_line(&mut line).is_err() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        let harness = value["harness"].as_str().unwrap_or("").to_string();
        let session = value["session_id"].as_str().unwrap_or("").to_string();
        if harness.is_empty() || session.is_empty() {
            continue;
        }
        out.push(CanonicalHeader { harness, session });
    }
    out
}

struct CoordinationScan {
    counts: CoordinationCounts,
    coverage: String,
    exchanges: Vec<ExchangeAcc>,
}

struct ExchangeAcc {
    thread: String,
    plan: Option<String>,
}

const MAX_RECEIPT: u64 = 64 * 1024;
const GROUPING_SCHEMA: &str = "stateroot.peer.grouping.v1";

fn read_coordination(
    project: &Path,
    query: &UsageQuery,
    notes: &mut Vec<String>,
) -> CoordinationScan {
    let Ok(mail) = Mailbox::open(project) else {
        return CoordinationScan {
            counts: CoordinationCounts {
                messages: None,
                wake_requests: None,
                native_acceptances: None,
                presentations: None,
            },
            coverage: "unavailable".into(),
            exchanges: Vec::new(),
        };
    };
    let (peers, more) = match mail.registrations_up_to(MAX_PEERS) {
        Ok(v) => v,
        Err(_) => {
            notes.push("peer registrations unreadable".into());
            return CoordinationScan {
                counts: CoordinationCounts {
                    messages: None,
                    wake_requests: None,
                    native_acceptances: None,
                    presentations: None,
                },
                coverage: "unavailable".into(),
                exchanges: Vec::new(),
            };
        }
    };
    if more {
        notes.push("peer registration listing hit the bound".into());
    }
    let mut messages = 0u64;
    let mut accepts = 0u64;
    let mut presentations = 0u64;
    let mut seen = HashSet::new();
    let mut exchanges = Vec::new();
    let mut remaining = MAX_MAIL;
    let mut partial = more;
    for peer in peers.into_iter().flatten() {
        let Ok(pending) = mail.pending_dir(&peer) else {
            continue;
        };
        let Some(dir) = pending.parent().map(Path::to_path_buf) else {
            continue;
        };
        inspect_optional_receipts(&dir, notes, &mut partial);
        for folder in ["pending", "presented"] {
            let Ok(entries) = fs::read_dir(dir.join(folder)) else {
                continue;
            };
            for entry in entries.flatten() {
                if remaining == 0 {
                    partial = true;
                    notes.push("peer mailbox listing hit the bound".into());
                    break;
                }
                remaining -= 1;
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                let Some(thread) = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(str::to_string)
                else {
                    continue;
                };
                if !thread.contains('@') {
                    continue;
                }
                let Some(bytes) = read_bounded(&path) else {
                    notes.push("unreadable peer receipt omitted".into());
                    partial = true;
                    continue;
                };
                let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
                    notes.push("unreadable peer receipt omitted".into());
                    partial = true;
                    continue;
                };
                let recipient = value["to"].as_str().unwrap_or(peer.address.as_str());
                let kind = value["kind"].as_str().unwrap_or("unknown");
                let leg = format!("{recipient}|{thread}|{kind}");
                if !seen.insert(leg) {
                    continue;
                }
                if value["thread"].as_str().is_some_and(|id| id != thread) {
                    notes.push("peer receipt identity mismatch omitted".into());
                    partial = true;
                    continue;
                }
                if let Some(filter) = &query.exchange {
                    if &thread != filter {
                        continue;
                    }
                }
                if let Some(plan) = query.plan.as_deref() {
                    if value["plan"].as_str() != Some(plan) {
                        continue;
                    }
                }
                messages += 1;
                if folder == "presented" {
                    presentations += 1;
                }
                if dir.join(format!("native-{thread}.json")).is_file() {
                    accepts += 1;
                }
                exchanges.push(ExchangeAcc {
                    thread,
                    plan: value["plan"].as_str().map(str::to_string),
                });
            }
        }
    }
    let coverage = if partial { "partial" } else { "observed" };
    CoordinationScan {
        counts: CoordinationCounts {
            messages: Some(messages),
            wake_requests: None,
            native_acceptances: Some(accepts),
            presentations: Some(presentations),
        },
        coverage: coverage.into(),
        exchanges,
    }
}

fn inspect_optional_receipts(dir: &Path, notes: &mut Vec<String>, partial: &mut bool) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut seen = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let grouping = name.starts_with("grouping-") && name.ends_with(".json");
        let suppressed = name.starts_with("wake-suppressed-") && name.ends_with(".json");
        if !grouping && !suppressed {
            continue;
        }
        if seen >= 64 {
            *partial = true;
            notes.push("optional peer grouping listing hit the bound".into());
            break;
        }
        seen += 1;
        let Some(bytes) = read_bounded(&entry.path()) else {
            *partial = true;
            notes.push("unreadable optional peer grouping receipt omitted".into());
            continue;
        };
        if grouping {
            match serde_json::from_slice::<Value>(&bytes) {
                Ok(value) if value["schema"].as_str() == Some(GROUPING_SCHEMA) => {}
                Ok(_) => notes.push("unknown peer grouping schema omitted".into()),
                Err(_) => {
                    *partial = true;
                    notes.push("unreadable optional peer grouping receipt omitted".into());
                }
            }
        }
        let _ = suppressed;
    }
}

fn read_bounded(path: &Path) -> Option<Vec<u8>> {
    let meta = fs::metadata(path).ok()?;
    if meta.len() > MAX_RECEIPT {
        return None;
    }
    fs::read(path).ok()
}

struct DelegationAcc {
    id: String,
    plan: Option<String>,
    harness: Option<String>,
    session: Option<String>,
}

fn read_delegations(project: &Path, notes: &mut Vec<String>) -> Vec<DelegationAcc> {
    let mut out = Vec::new();
    for entry in delegation_status::read_entries(project) {
        match entry {
            DelegationEntry::Record(_, record) => {
                let Some(id) = record["id"].as_str() else {
                    continue;
                };
                out.push(DelegationAcc {
                    id: id.to_string(),
                    plan: record["plan_id"].as_str().map(str::to_string),
                    harness: record["harness"].as_str().map(str::to_string),
                    session: record["session"]
                        .as_str()
                        .or_else(|| record["native_session"].as_str())
                        .map(str::to_string),
                });
            }
            DelegationEntry::Degraded { .. } => {
                notes.push("degraded delegation record omitted from usage grouping".into());
            }
        }
    }
    out
}

fn matches_filters(
    row: &SessionAcc,
    query: &UsageQuery,
    delegations: &[DelegationAcc],
    coordination: &CoordinationScan,
) -> bool {
    if let Some(harness) = &query.harness {
        if &row.harness != harness {
            return false;
        }
    }
    if let Some(session) = &query.session {
        if &row.session != session {
            return false;
        }
    }
    if let Some(plan) = &query.plan {
        if !row_maps_to_plan(row, plan, delegations, coordination) {
            return false;
        }
    }
    if let Some(delegation) = &query.delegation {
        if !row_maps_to_delegation(row, delegation, delegations) {
            return false;
        }
    }
    if let Some(exchange) = &query.exchange {
        if !row.exchanges.contains(exchange) {
            return false;
        }
    }
    true
}

fn row_maps_to_plan(
    row: &SessionAcc,
    plan: &str,
    delegations: &[DelegationAcc],
    coordination: &CoordinationScan,
) -> bool {
    if delegations.iter().any(|d| {
        d.plan.as_deref() == Some(plan)
            && d.harness.as_deref() == Some(row.harness.as_str())
            && d.session.as_deref() == Some(row.session.as_str())
    }) {
        return true;
    }
    row.turns_detail.iter().any(|turn| {
        turn.unique_exchange().is_some_and(|thread| {
            coordination
                .exchanges
                .iter()
                .any(|e| e.thread == thread && e.plan.as_deref() == Some(plan))
        })
    }) || row.exchanges.iter().any(|thread| {
        coordination
            .exchanges
            .iter()
            .any(|e| &e.thread == thread && e.plan.as_deref() == Some(plan))
    })
}

fn row_maps_to_delegation(
    row: &SessionAcc,
    delegation: &str,
    delegations: &[DelegationAcc],
) -> bool {
    delegations.iter().any(|d| {
        d.id == delegation
            && d.harness.as_deref() == Some(row.harness.as_str())
            && d.session.as_deref() == Some(row.session.as_str())
    })
}

fn project_attribution(
    row: &mut SessionAcc,
    query: &UsageQuery,
    delegations: &[DelegationAcc],
    coordination: &CoordinationScan,
    notes: &mut Vec<String>,
) {
    if query.delegation.is_some() && query.exchange.is_none() && query.plan.is_none() {
        // Exact harness+session delegation records independently name the session.
        return;
    }
    if row.turns_detail.is_empty() {
        if query.exchange.is_some() || query.plan.is_some() {
            row.tokens = None;
            row.token_coverage = "unavailable".into();
            row.turns = TurnCounts {
                human: None,
                peer: None,
                unknown: None,
                model_calls: None,
            };
        }
        return;
    }

    let mut tokens = TokenCounts::default();
    let mut any_tokens = false;
    let mut human = 0u64;
    let mut peer = 0u64;
    let mut unknown = 0u64;
    let mut model_calls = 0u64;
    let mut shared = false;
    let mut seen_peer = BTreeSet::new();

    for turn in &row.turns_detail {
        if !turn_matches_attribution(turn, query, row, delegations, coordination) {
            continue;
        }
        if turn.shared_exchanges() {
            shared = true;
            continue;
        }
        if turn.tokens.any() {
            tokens.add_assign(&turn.tokens);
            any_tokens = true;
        }
        model_calls = model_calls.saturating_add(turn.model_calls);
        match turn.kind.as_str() {
            "peer" => {
                if let Some(thread) = turn.unique_exchange() {
                    if seen_peer.insert(thread.to_string()) {
                        peer += 1;
                    }
                } else {
                    peer += 1;
                }
            }
            "human" => human += 1,
            _ => unknown += 1,
        }
    }

    if shared {
        notes.push(format!(
            "session {} has non-attributable tokens from a turn with several delivery identities",
            row.session
        ));
    }
    if shared && !any_tokens {
        row.tokens = None;
        row.token_coverage = "unavailable".into();
    } else if any_tokens {
        row.tokens = Some(tokens);
        if shared || row.token_coverage == "partial" {
            row.token_coverage = "partial".into();
        } else {
            row.token_coverage = "observed".into();
        }
    } else {
        row.tokens = None;
        row.token_coverage = "unavailable".into();
    }
    row.turns = TurnCounts {
        human: Some(human),
        peer: Some(peer),
        unknown: Some(unknown),
        model_calls: Some(model_calls),
    };
}

fn turn_matches_attribution(
    turn: &codex::TurnSlice,
    query: &UsageQuery,
    row: &SessionAcc,
    delegations: &[DelegationAcc],
    coordination: &CoordinationScan,
) -> bool {
    if let Some(exchange) = &query.exchange {
        if !turn.exchanges.contains(exchange) {
            return false;
        }
    }
    if let Some(plan) = &query.plan {
        let plan_turn = turn.exchanges.iter().any(|thread| {
            coordination
                .exchanges
                .iter()
                .any(|e| &e.thread == thread && e.plan.as_deref() == Some(plan))
        });
        let delegated = delegations.iter().any(|d| {
            d.plan.as_deref() == Some(plan)
                && d.harness.as_deref() == Some(row.harness.as_str())
                && d.session.as_deref() == Some(row.session.as_str())
        });
        if !plan_turn && !delegated {
            return false;
        }
    }
    true
}

fn build_groups(
    rows: &[SessionAcc],
    delegations: &[DelegationAcc],
    coordination: &CoordinationScan,
    query: &UsageQuery,
) -> Groups {
    let mut harness: BTreeMap<String, GroupRow> = BTreeMap::new();
    let mut session: Vec<GroupRow> = Vec::new();
    for row in rows {
        let entry = harness.entry(row.harness.clone()).or_insert(GroupRow {
            key: row.harness.clone(),
            tokens: None,
            sessions: 0,
        });
        entry.sessions += 1;
        if let Some(tokens) = &row.tokens {
            let mut total = entry.tokens.clone().unwrap_or_default();
            total.add_assign(tokens);
            entry.tokens = Some(total);
        }
        session.push(GroupRow {
            key: format!("{}:{}", row.harness, row.session),
            tokens: row.tokens.clone(),
            sessions: 1,
        });
    }
    let mut plan_keys: BTreeSet<String> = BTreeSet::new();
    for d in delegations {
        if let Some(plan) = &d.plan {
            if query.plan.as_ref().is_none_or(|p| p == plan) {
                plan_keys.insert(plan.clone());
            }
        }
    }
    for e in &coordination.exchanges {
        if let Some(plan) = &e.plan {
            if query.plan.as_ref().is_none_or(|p| p == plan) {
                plan_keys.insert(plan.clone());
            }
        }
    }
    Groups {
        harness: harness.into_values().collect(),
        session,
        plan: plan_keys
            .into_iter()
            .map(|key| group_for_plan(&key, rows, delegations, coordination, query))
            .collect(),
        delegation: delegations
            .iter()
            .filter(|d| query.delegation.as_ref().is_none_or(|id| id == &d.id))
            .filter(|d| {
                query
                    .plan
                    .as_ref()
                    .is_none_or(|p| d.plan.as_ref() == Some(p))
            })
            .map(|d| {
                group_for_mapped_rows(&d.id, rows, |row| {
                    row_maps_to_delegation(row, &d.id, delegations)
                })
            })
            .collect(),
        exchange: {
            let mut seen = BTreeSet::new();
            coordination
                .exchanges
                .iter()
                .filter(|e| query.exchange.as_ref().is_none_or(|id| &e.thread == id))
                .filter(|e| seen.insert(e.thread.clone()))
                .map(|e| group_for_exchange(&e.thread, rows, query))
                .collect()
        },
    }
}

fn group_for_mapped_rows(
    key: &str,
    rows: &[SessionAcc],
    maps: impl Fn(&SessionAcc) -> bool,
) -> GroupRow {
    let mut sessions = 0u64;
    let mut tokens = TokenCounts::default();
    let mut any_tokens = false;
    for row in rows.iter().filter(|row| maps(row)) {
        sessions += 1;
        if let Some(row_tokens) = &row.tokens {
            tokens.add_assign(row_tokens);
            any_tokens = true;
        }
    }
    GroupRow {
        key: key.to_string(),
        tokens: if any_tokens { Some(tokens) } else { None },
        sessions,
    }
}

fn group_for_exchange(thread: &str, rows: &[SessionAcc], query: &UsageQuery) -> GroupRow {
    let mut sessions = 0u64;
    let mut tokens = TokenCounts::default();
    let mut any_tokens = false;
    for row in rows {
        let mentions = row.exchanges.contains(thread)
            || row
                .turns_detail
                .iter()
                .any(|turn| turn.exchanges.contains(thread));
        if !mentions {
            continue;
        }
        sessions += 1;
        if query.exchange.is_some() {
            if let Some(row_tokens) = &row.tokens {
                tokens.add_assign(row_tokens);
                any_tokens = true;
            }
            continue;
        }
        for turn in &row.turns_detail {
            if turn.unique_exchange() == Some(thread) && turn.tokens.any() {
                tokens.add_assign(&turn.tokens);
                any_tokens = true;
            }
        }
    }
    GroupRow {
        key: thread.to_string(),
        tokens: if any_tokens { Some(tokens) } else { None },
        sessions,
    }
}

fn group_for_plan(
    plan: &str,
    rows: &[SessionAcc],
    delegations: &[DelegationAcc],
    coordination: &CoordinationScan,
    query: &UsageQuery,
) -> GroupRow {
    let mut sessions = 0u64;
    let mut tokens = TokenCounts::default();
    let mut any_tokens = false;
    for row in rows {
        if !row_maps_to_plan(row, plan, delegations, coordination) {
            continue;
        }
        sessions += 1;
        let delegated = delegations.iter().any(|d| {
            d.plan.as_deref() == Some(plan)
                && d.harness.as_deref() == Some(row.harness.as_str())
                && d.session.as_deref() == Some(row.session.as_str())
        });
        if delegated {
            if let Some(row_tokens) = &row.tokens {
                tokens.add_assign(row_tokens);
                any_tokens = true;
            }
            continue;
        }
        if query.plan.is_some() {
            if let Some(row_tokens) = &row.tokens {
                tokens.add_assign(row_tokens);
                any_tokens = true;
            }
            continue;
        }
        for turn in &row.turns_detail {
            let matches = turn.exchanges.iter().any(|thread| {
                coordination
                    .exchanges
                    .iter()
                    .any(|e| &e.thread == thread && e.plan.as_deref() == Some(plan))
            });
            if !matches {
                continue;
            }
            if turn.shared_exchanges() {
                continue;
            }
            if turn.unique_exchange().is_some() && turn.tokens.any() {
                tokens.add_assign(&turn.tokens);
                any_tokens = true;
            }
        }
    }
    GroupRow {
        key: plan.to_string(),
        tokens: if any_tokens { Some(tokens) } else { None },
        sessions,
    }
}

/// Resolve the native home used for eligible transcript reads.
pub fn native_home() -> Result<std::path::PathBuf, String> {
    harness_install::home_dir().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::codex::fixture;
    use std::io::Write;

    fn init_project(dir: &Path) {
        fs::create_dir_all(dir.join(".stateroot")).unwrap();
        fs::write(
            dir.join(".stateroot/manifest.json"),
            r#"{"project_id":"proj-usage","name":"usage"}"#,
        )
        .unwrap();
    }

    fn write_rollout(home: &Path, project: &Path, name: &str, body: &str) {
        let dir = home.join(".codex/sessions/2027/01/01");
        fs::create_dir_all(&dir).unwrap();
        let mut text = format!(
            r#"{{"type":"session_meta","payload":{{"id":"{name}","cwd":{},"timestamp":"2027-01-01T00:00:00Z"}}}}
"#,
            serde_json::to_string(&project.to_string_lossy()).unwrap()
        );
        text.push_str(body);
        fs::write(dir.join(format!("rollout-{name}.jsonl")), text).unwrap();
    }

    #[test]
    fn last_usage_is_summed_without_cumulative_double_count() {
        let project = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        init_project(project.path());
        write_rollout(
            home.path(),
            project.path(),
            "ses-human",
            &fixture::human_two_calls(),
        );
        let report = collect(project.path(), home.path(), &UsageQuery::default()).unwrap();
        let tokens = report.tokens.as_ref().expect("observed tokens");
        assert_eq!(tokens.raw_input, Some(30));
        assert_eq!(tokens.cached_input, Some(10));
        assert_eq!(tokens.uncached_input, Some(20));
        assert_eq!(tokens.output, Some(7));
        assert_eq!(report.turns.human, Some(1));
        assert_eq!(report.turns.model_calls, Some(2));
        assert!(report.price.is_none());
        let json = serde_json::to_string(&report).unwrap();
        assert!(!json.contains("hello user prompt"));
        assert!(!json.contains(project.path().to_string_lossy().as_ref()));
    }

    #[test]
    fn duplicate_retry_and_truncated_tail_do_not_invent_or_double_count() {
        let project = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        init_project(project.path());
        write_rollout(
            home.path(),
            project.path(),
            "ses-dup",
            &fixture::duplicate_and_truncated(),
        );
        let report = collect(project.path(), home.path(), &UsageQuery::default()).unwrap();
        let tokens = report.tokens.as_ref().expect("tokens");
        assert_eq!(tokens.raw_input, Some(10));
        assert_eq!(tokens.output, Some(2));
        assert_eq!(report.coverage.state, "partial");
        assert!(report
            .coverage
            .notes
            .iter()
            .any(|n| n.contains("truncated")));
    }

    #[test]
    fn unsupported_sessions_omit_tokens_instead_of_zero() {
        let project = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        init_project(project.path());
        let store = sessions::store_dir(project.path());
        fs::create_dir_all(&store).unwrap();
        let mut file = fs::File::create(store.join("cursor__abc.jsonl")).unwrap();
        writeln!(
            file,
            r#"{{"schema":"stateroot.session.v1","harness":"cursor","session_id":"abc","cwd":"x"}}"#
        )
        .unwrap();
        writeln!(
            file,
            r#"{{"type":"message","role":"user","content":"secret prompt"}}"#
        )
        .unwrap();
        let report = collect(project.path(), home.path(), &UsageQuery::default()).unwrap();
        assert!(report.tokens.is_none());
        assert_eq!(
            report.sessions[0].token_coverage.as_deref(),
            Some("unsupported")
        );
        assert!(report.sessions[0].tokens.is_none());
        let json = serde_json::to_string(&report).unwrap();
        assert!(!json.contains("secret prompt"));
        assert!(!json.contains("\"raw_input\":0"));
    }

    #[test]
    fn peer_turn_and_coordination_receipts_stay_distinct() {
        let project = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        init_project(project.path());
        write_rollout(
            home.path(),
            project.path(),
            "ses-peer",
            &fixture::peer_turn(),
        );
        let report = collect(project.path(), home.path(), &UsageQuery::default()).unwrap();
        assert_eq!(report.turns.peer, Some(1));
        assert_eq!(report.turns.human, Some(0));
        assert!(report.coordination.messages.is_none());
        assert_eq!(report.coverage.coordination, "unavailable");
    }

    #[test]
    fn repeated_peer_delivery_retry_counts_once() {
        let project = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        init_project(project.path());
        write_rollout(
            home.path(),
            project.path(),
            "ses-retry",
            concat!(
                "{\"timestamp\":\"2027-01-01T00:00:01Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\",\"turn_id\":\"t-peer\",\"turn_trigger\":\"queue\"}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:02Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"StateRoot peer delivery abcdef0123456789abcdef0123456789@aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa for aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\\nquestion\"}]}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:03Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"last_token_usage\":{\"input_tokens\":8,\"cached_input_tokens\":0,\"output_tokens\":1},\"total_token_usage\":{\"input_tokens\":8,\"cached_input_tokens\":0,\"output_tokens\":1}}}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:04Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"turn_id\":\"t-peer\"}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:05Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\",\"turn_id\":\"t-peer-retry\",\"turn_trigger\":\"queue\"}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:06Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"StateRoot peer delivery abcdef0123456789abcdef0123456789@aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa for aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\\nquestion\"}]}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:07Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"last_token_usage\":{\"input_tokens\":4,\"cached_input_tokens\":0,\"output_tokens\":1},\"total_token_usage\":{\"input_tokens\":12,\"cached_input_tokens\":0,\"output_tokens\":2}}}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:08Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"turn_id\":\"t-peer-retry\"}}\n"
            ),
        );
        let report = collect(project.path(), home.path(), &UsageQuery::default()).unwrap();
        assert_eq!(report.turns.peer, Some(1));
        assert_eq!(report.turns.human, Some(0));
        assert_eq!(report.tokens.as_ref().and_then(|t| t.raw_input), Some(12));
    }

    #[test]
    fn quoting_peer_show_stays_human() {
        let project = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        init_project(project.path());
        write_rollout(
            home.path(),
            project.path(),
            "ses-quote",
            concat!(
                "{\"timestamp\":\"2027-01-01T00:00:01Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\",\"turn_id\":\"t-q\",\"turn_trigger\":\"composer\"}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:02Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"please inspect with `stateroot peer show abcdef`\"}]}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:03Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"last_token_usage\":{\"input_tokens\":5,\"cached_input_tokens\":0,\"output_tokens\":1},\"total_token_usage\":{\"input_tokens\":5,\"cached_input_tokens\":0,\"output_tokens\":1}}}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:04Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"turn_id\":\"t-q\"}}\n"
            ),
        );
        let report = collect(project.path(), home.path(), &UsageQuery::default()).unwrap();
        assert_eq!(report.turns.human, Some(1));
        assert_eq!(report.turns.peer, Some(0));
    }

    #[test]
    fn exchange_filter_without_session_mapping_omits_unrelated_tokens() {
        let project = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        init_project(project.path());
        write_rollout(
            home.path(),
            project.path(),
            "ses-a",
            concat!(
                "{\"timestamp\":\"2027-01-01T00:00:01Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"human a\"}]}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:02Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"last_token_usage\":{\"input_tokens\":120,\"cached_input_tokens\":0,\"output_tokens\":1},\"total_token_usage\":{\"input_tokens\":120,\"cached_input_tokens\":0,\"output_tokens\":1}}}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:03Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\"}}\n"
            ),
        );
        write_rollout(
            home.path(),
            project.path(),
            "ses-b",
            concat!(
                "{\"timestamp\":\"2027-01-01T00:00:01Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"human b\"}]}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:02Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"last_token_usage\":{\"input_tokens\":240,\"cached_input_tokens\":0,\"output_tokens\":1},\"total_token_usage\":{\"input_tokens\":240,\"cached_input_tokens\":0,\"output_tokens\":1}}}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:03Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\"}}\n"
            ),
        );
        let query = UsageQuery {
            exchange: Some("missing-exchange".into()),
            ..UsageQuery::default()
        };
        let report = collect(project.path(), home.path(), &query).unwrap();
        assert!(report.tokens.is_none());
        assert!(report.sessions.is_empty());
    }

    #[test]
    fn explicit_rates_are_required_for_price() {
        let project = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        init_project(project.path());
        write_rollout(
            home.path(),
            project.path(),
            "ses-human",
            &fixture::human_two_calls(),
        );
        let query = UsageQuery {
            input_rate: Some(1.0),
            output_rate: Some(2.0),
            cached_input_rate: Some(0.5),
            ..UsageQuery::default()
        };
        let report = collect(project.path(), home.path(), &query).unwrap();
        let price = report.price.as_ref().expect("priced");
        // uncached 20 * 1 + cached 10 * 0.5 + output 7 * 2, per million
        let expected = 20.0 / 1_000_000.0 + 5.0 / 1_000_000.0 + 14.0 / 1_000_000.0;
        assert!((price.currency_units - expected).abs() < 1e-12);
    }

    #[test]
    fn deterministic_benchmark_covers_manual_peer_burst_incomplete_unsupported() {
        let project = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        init_project(project.path());
        write_rollout(
            home.path(),
            project.path(),
            "manual",
            &fixture::human_two_calls(),
        );
        write_rollout(home.path(), project.path(), "peer", &fixture::peer_turn());
        write_rollout(
            home.path(),
            project.path(),
            "burst",
            &fixture::duplicate_and_truncated(),
        );
        write_rollout(
            home.path(),
            project.path(),
            "incomplete",
            &fixture::incomplete_event(),
        );
        let store = sessions::store_dir(project.path());
        fs::create_dir_all(&store).unwrap();
        fs::write(
            store.join("claude__x.jsonl"),
            r#"{"schema":"stateroot.session.v1","harness":"claude","session_id":"x","cwd":"x"}
"#,
        )
        .unwrap();
        let started = Instant::now();
        let report = collect(project.path(), home.path(), &UsageQuery::default()).unwrap();
        let elapsed = started.elapsed();
        assert_eq!(report.turns.human, Some(3));
        assert_eq!(report.turns.peer, Some(1));
        assert!(report.tokens.is_some());
        assert!(report
            .sessions
            .iter()
            .any(|s| s.harness == "claude" && s.token_coverage.as_deref() == Some("unsupported")));
        assert!(
            elapsed.as_millis() < 5_000,
            "fixture collect should stay bounded, took {elapsed:?}"
        );
        eprintln!(
            "usage benchmark correctness=ok latency_ms={} overhead_ms={}",
            report.elapsed_ms,
            elapsed.as_millis()
        );
    }

    #[test]
    fn mixed_session_exchange_filter_keeps_only_the_peer_turn_delta() {
        let project = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        init_project(project.path());
        write_rollout(
            home.path(),
            project.path(),
            "ses-mixed",
            concat!(
                "{\"timestamp\":\"2027-01-01T00:00:01Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\",\"turn_id\":\"t-peer\",\"turn_trigger\":\"queue\"}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:02Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"StateRoot peer delivery abcdef0123456789abcdef0123456789@aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa for aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\\nqueued delivery\"}]}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:03Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"last_token_usage\":{\"input_tokens\":120,\"cached_input_tokens\":24,\"output_tokens\":10},\"total_token_usage\":{\"input_tokens\":120,\"cached_input_tokens\":24,\"output_tokens\":10}}}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:04Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"turn_id\":\"t-peer\"}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:05Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\",\"turn_id\":\"t-human\",\"turn_trigger\":\"composer\"}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:06Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"continue after the delivery\"}]}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:07Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"last_token_usage\":{\"input_tokens\":240,\"cached_input_tokens\":24,\"output_tokens\":10},\"total_token_usage\":{\"input_tokens\":360,\"cached_input_tokens\":48,\"output_tokens\":20}}}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:08Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"turn_id\":\"t-human\"}}\n"
            ),
        );
        let unfiltered = collect(project.path(), home.path(), &UsageQuery::default()).unwrap();
        let tokens = unfiltered.tokens.as_ref().expect("session tokens");
        assert_eq!(tokens.raw_input, Some(360));
        assert_eq!(tokens.cached_input, Some(48));
        assert_eq!(tokens.uncached_input, Some(312));
        assert_eq!(tokens.output, Some(20));
        assert_eq!(unfiltered.turns.peer, Some(1));
        assert_eq!(unfiltered.turns.human, Some(1));

        let session = UsageQuery {
            session: Some("ses-mixed".into()),
            ..UsageQuery::default()
        };
        let session_only = collect(project.path(), home.path(), &session).unwrap();
        assert_eq!(
            session_only.tokens.as_ref().and_then(|t| t.raw_input),
            Some(360)
        );

        let query = UsageQuery {
            exchange: Some(
                "abcdef0123456789abcdef0123456789@aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            ),
            ..UsageQuery::default()
        };
        let filtered = collect(project.path(), home.path(), &query).unwrap();
        let exchange = filtered.tokens.as_ref().expect("exchange tokens");
        assert_eq!(exchange.raw_input, Some(120));
        assert_eq!(exchange.cached_input, Some(24));
        assert_eq!(exchange.uncached_input, Some(96));
        assert_eq!(exchange.output, Some(10));
        assert_eq!(filtered.turns.peer, Some(1));
        assert_eq!(filtered.turns.human, Some(0));
        let json = serde_json::to_string(&filtered).unwrap();
        assert!(!json.contains("queued delivery"));
        assert!(!json.contains("continue after the delivery"));
    }

    #[test]
    fn composer_quote_of_an_old_delivery_stays_out_of_the_exchange() {
        let project = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        init_project(project.path());
        write_rollout(
            home.path(),
            project.path(),
            "ses-quote-mixed",
            concat!(
                "{\"timestamp\":\"2027-01-01T00:00:01Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\",\"turn_id\":\"t-peer\",\"turn_trigger\":\"queue\"}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:02Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"StateRoot peer delivery abcdef0123456789abcdef0123456789@aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa for aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\\nqueued delivery\"}]}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:03Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"last_token_usage\":{\"input_tokens\":120,\"cached_input_tokens\":24,\"output_tokens\":10},\"total_token_usage\":{\"input_tokens\":120,\"cached_input_tokens\":24,\"output_tokens\":10}}}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:04Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"turn_id\":\"t-peer\"}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:05Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\",\"turn_id\":\"t-quote\",\"turn_trigger\":\"composer\"}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:06Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"StateRoot peer delivery abcdef0123456789abcdef0123456789@aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa for aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\\ncomposer quote\"}]}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:07Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"last_token_usage\":{\"input_tokens\":30,\"cached_input_tokens\":0,\"output_tokens\":2},\"total_token_usage\":{\"input_tokens\":150,\"cached_input_tokens\":24,\"output_tokens\":12}}}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:08Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"turn_id\":\"t-quote\"}}\n"
            ),
        );
        let unfiltered = collect(project.path(), home.path(), &UsageQuery::default()).unwrap();
        assert_eq!(unfiltered.turns.peer, Some(1));
        assert_eq!(unfiltered.turns.human, Some(1));
        assert_eq!(
            unfiltered.tokens.as_ref().and_then(|t| t.raw_input),
            Some(150)
        );
        let query = UsageQuery {
            exchange: Some(
                "abcdef0123456789abcdef0123456789@aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            ),
            ..UsageQuery::default()
        };
        let filtered = collect(project.path(), home.path(), &query).unwrap();
        assert_eq!(
            filtered.tokens.as_ref().and_then(|t| t.raw_input),
            Some(120)
        );
        assert_eq!(filtered.turns.peer, Some(1));
        assert_eq!(filtered.turns.human, Some(0));
        let json = serde_json::to_string(&filtered).unwrap();
        assert!(!json.contains("composer quote"));
    }

    #[test]
    fn joined_deliveries_in_one_turn_leave_exchange_tokens_unavailable() {
        let project = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        init_project(project.path());
        write_rollout(
            home.path(),
            project.path(),
            "ses-join",
            concat!(
                "{\"timestamp\":\"2027-01-01T00:00:01Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\",\"turn_id\":\"t-join\",\"turn_trigger\":\"queue\"}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:02Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"StateRoot peer delivery abcdef0123456789abcdef0123456789@aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa for aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\\nfirst\\n\\nStateRoot peer delivery fedcba9876543210fedcba9876543210@bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb for bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\\nsecond\"}]}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:03Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"last_token_usage\":{\"input_tokens\":80,\"cached_input_tokens\":10,\"output_tokens\":4},\"total_token_usage\":{\"input_tokens\":80,\"cached_input_tokens\":10,\"output_tokens\":4}}}}\n",
                "{\"timestamp\":\"2027-01-01T00:00:04Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"turn_id\":\"t-join\"}}\n"
            ),
        );
        let unfiltered = collect(project.path(), home.path(), &UsageQuery::default()).unwrap();
        assert_eq!(
            unfiltered.tokens.as_ref().and_then(|t| t.raw_input),
            Some(80)
        );
        let query = UsageQuery {
            exchange: Some(
                "abcdef0123456789abcdef0123456789@aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            ),
            input_rate: Some(1.0),
            output_rate: Some(2.0),
            ..UsageQuery::default()
        };
        let filtered = collect(project.path(), home.path(), &query).unwrap();
        assert!(filtered.tokens.is_none());
        assert!(filtered.price.is_none());
        assert!(filtered
            .coverage
            .notes
            .iter()
            .any(|note| note.contains("non-attributable")));
    }
}
