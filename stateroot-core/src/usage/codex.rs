//! Bounded Codex usage reader. Streams rollout JSONL and keeps only counters
//! and turn identifiers — never prompt or transcript text.

use std::collections::{BTreeSet, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

use serde_json::Value;

use super::TokenCounts;
use crate::harness_install::paths;
use crate::transcripts::{codex, cwd_matches, walk_files};

const MAX_FILES: usize = 256;
const MAX_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct TurnSlice {
    pub kind: String,
    pub exchanges: BTreeSet<String>,
    pub tokens: TokenCounts,
    pub model_calls: u64,
}

impl TurnSlice {
    pub fn unique_exchange(&self) -> Option<&str> {
        if self.kind == "peer" && self.exchanges.len() == 1 {
            self.exchanges.iter().next().map(String::as_str)
        } else {
            None
        }
    }

    pub fn shared_exchanges(&self) -> bool {
        self.exchanges.len() > 1
    }
}

#[derive(Debug, Clone)]
pub struct CodexSessionUsage {
    pub harness: String,
    pub session: String,
    pub tokens: TokenCounts,
    pub human_turns: u64,
    pub peer_turns: u64,
    pub unknown_turns: u64,
    pub model_calls: u64,
    pub partial: bool,
    pub cache_error: bool,
    pub exchanges: BTreeSet<String>,
    pub turns: Vec<TurnSlice>,
}

pub fn read_project(home: &Path, project: &Path) -> (Vec<CodexSessionUsage>, Vec<String>) {
    let mut notes = Vec::new();
    let rollout = |p: &Path| {
        p.file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.starts_with("rollout-") && n.ends_with(".jsonl"))
            .unwrap_or(false)
    };
    let (sessions, archived) = paths::codex_transcript_roots(home);
    let mut files = walk_files(&sessions, &rollout);
    files.extend(walk_files(&archived, &rollout));
    if files.len() > MAX_FILES {
        notes.push("codex session listing hit the bound; remaining files omitted".into());
        files.truncate(MAX_FILES);
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for file in files {
        match parse_file(&file, project) {
            ParseOutcome::Skip => {}
            ParseOutcome::Unreadable => {
                notes.push("unreadable codex rollout omitted".into());
            }
            ParseOutcome::Session(session) => {
                if seen.insert(session.session.clone()) {
                    if session.partial {
                        notes.push(format!(
                            "codex session {} truncated or incomplete",
                            session.session
                        ));
                    }
                    out.push(session);
                }
            }
        }
    }
    (out, notes)
}

enum ParseOutcome {
    Skip,
    Unreadable,
    Session(CodexSessionUsage),
}

fn parse_file(path: &Path, project: &Path) -> ParseOutcome {
    let Ok(meta) = std::fs::metadata(path) else {
        return ParseOutcome::Unreadable;
    };
    let truncated_file = meta.len() > MAX_BYTES;
    let Ok(file) = File::open(path) else {
        return ParseOutcome::Unreadable;
    };
    let reader = BufReader::new(file.take(MAX_BYTES));
    let mut lines = reader.lines();
    let Some(Ok(first)) = lines.next() else {
        return ParseOutcome::Unreadable;
    };
    let Ok(meta_json) = serde_json::from_str::<Value>(first.trim()) else {
        return ParseOutcome::Skip;
    };
    if meta_json.get("type").and_then(|v| v.as_str()) != Some("session_meta") {
        return ParseOutcome::Skip;
    }
    let payload = meta_json.get("payload").cloned().unwrap_or(Value::Null);
    let cwd = payload.get("cwd").and_then(|v| v.as_str()).unwrap_or("");
    if !cwd_matches(cwd, project) {
        return ParseOutcome::Skip;
    }
    let session = codex::session_id_from_payload(&payload).unwrap_or_else(|| "unknown".into());

    let mut tokens = TokenCounts::default();
    let mut human_turns = 0u64;
    let mut peer_turns = 0u64;
    let mut unknown_turns = 0u64;
    let mut model_calls = 0u64;
    let mut cache_error = false;
    let mut partial = truncated_file;
    let mut current_kind: Option<&'static str> = None;
    let mut current_exchanges = BTreeSet::new();
    let mut current_tokens = TokenCounts::default();
    let mut current_calls = 0u64;
    let mut prev_total: Option<TokenCounts> = None;
    let mut seen_events: HashSet<String> = HashSet::new();
    let mut seen_deliveries: HashSet<String> = HashSet::new();
    let mut exchanges = BTreeSet::new();
    let mut turns = Vec::new();
    let mut open_turn = false;
    let mut turn_trigger: Option<String> = None;
    let mut turn_attribution: Option<String> = None;

    for line in lines {
        let Ok(line) = line else {
            partial = true;
            break;
        };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(event) = serde_json::from_str::<Value>(&line) else {
            partial = true;
            continue;
        };
        let event_type = event.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let payload = event.get("payload").cloned().unwrap_or(Value::Null);
        let payload_type = payload.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match (event_type, payload_type) {
            ("event_msg", "task_started") => {
                turn_trigger = payload
                    .get("turn_trigger")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                if let Some(attr) = attribution_of(&payload) {
                    turn_attribution = Some(attr);
                }
            }
            ("event_msg", "turn_attribution") => {
                if let Some(attr) = attribution_of(&payload) {
                    turn_attribution = Some(attr);
                }
                if let Some(trigger) = payload.get("turn_trigger").and_then(|v| v.as_str()) {
                    turn_trigger = Some(trigger.to_string());
                }
            }
            ("response_item", "message")
                if payload.get("role").and_then(|v| v.as_str()) == Some("user") =>
            {
                if !open_turn {
                    let (kind, deliveries) = classify_user(
                        &payload,
                        turn_trigger.as_deref(),
                        turn_attribution.as_deref(),
                    );
                    current_kind = Some(kind);
                    current_exchanges = deliveries.iter().cloned().collect();
                    open_turn = true;
                    match kind {
                        "peer" => {
                            for thread in &deliveries {
                                exchanges.insert(thread.clone());
                            }
                            match deliveries.as_slice() {
                                [thread] => {
                                    if seen_deliveries.insert(thread.clone()) {
                                        peer_turns += 1;
                                    }
                                }
                                _ => peer_turns += 1,
                            }
                        }
                        "human" => human_turns += 1,
                        _ => unknown_turns += 1,
                    }
                }
            }
            ("event_msg", "task_complete") => {
                close_turn(
                    &mut turns,
                    &mut current_kind,
                    &mut current_exchanges,
                    &mut current_tokens,
                    &mut current_calls,
                );
                open_turn = false;
                turn_trigger = None;
                turn_attribution = None;
            }
            ("event_msg", "token_count") => {
                let stamp = event
                    .get("timestamp")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let info = payload.get("info").cloned().unwrap_or(Value::Null);
                let fingerprint = format!("{stamp}|{}", info);
                if !seen_events.insert(fingerprint) {
                    continue;
                }
                match call_usage(&info, prev_total.as_ref()) {
                    CallUsage::Observed { call, total, cache } => {
                        tokens.add_assign(&call);
                        current_tokens.add_assign(&call);
                        model_calls += 1;
                        current_calls += 1;
                        cache_error |= cache;
                        if let Some(total) = total {
                            prev_total = Some(total);
                        }
                        if current_kind.is_none() && !open_turn {
                            unknown_turns += 1;
                            open_turn = true;
                            current_kind = Some("unknown");
                        }
                    }
                    CallUsage::Incomplete => {
                        partial = true;
                    }
                    CallUsage::CacheError => {
                        cache_error = true;
                        partial = true;
                    }
                }
            }
            _ => {}
        }
    }
    close_turn(
        &mut turns,
        &mut current_kind,
        &mut current_exchanges,
        &mut current_tokens,
        &mut current_calls,
    );

    ParseOutcome::Session(CodexSessionUsage {
        harness: "codex".into(),
        session,
        tokens,
        human_turns,
        peer_turns,
        unknown_turns,
        model_calls,
        partial,
        cache_error,
        exchanges,
        turns,
    })
}

fn close_turn(
    turns: &mut Vec<TurnSlice>,
    kind: &mut Option<&'static str>,
    exchanges: &mut BTreeSet<String>,
    tokens: &mut TokenCounts,
    model_calls: &mut u64,
) {
    if let Some(kind) = kind.take() {
        turns.push(TurnSlice {
            kind: kind.into(),
            exchanges: std::mem::take(exchanges),
            tokens: std::mem::take(tokens),
            model_calls: std::mem::take(model_calls),
        });
    } else {
        exchanges.clear();
        *tokens = TokenCounts::default();
        *model_calls = 0;
    }
}

fn attribution_of(payload: &Value) -> Option<String> {
    payload
        .get("turn_attribution")
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

fn classify_user(
    payload: &Value,
    trigger: Option<&str>,
    attribution: Option<&str>,
) -> (&'static str, Vec<String>) {
    let text = message_text(payload);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return ("unknown", Vec::new());
    }
    if trigger == Some("composer") {
        return ("human", Vec::new());
    }
    let deliveries = delivery_identities(trimmed);
    let has_delivery = !deliveries.is_empty();
    match (has_delivery, trigger, attribution) {
        (true, Some("queue"), _) | (true, None, Some("peer" | "queue")) => ("peer", deliveries),
        (true, None, None) => ("peer", deliveries),
        (true, Some(_), _) | (true, _, Some(_)) => ("unknown", deliveries),
        (false, Some("queue"), _) | (false, _, Some("peer" | "queue")) => ("unknown", Vec::new()),
        (false, _, _) => ("human", Vec::new()),
    }
}

fn delivery_identities(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        if let Some(thread) = delivery_identity(line.trim()) {
            if !out.iter().any(|seen| seen == &thread) {
                out.push(thread);
            }
        }
    }
    out
}

fn delivery_identity(text: &str) -> Option<String> {
    let rest = text.strip_prefix("StateRoot peer delivery ")?;
    let (thread, recipient) = rest.split_once(" for ")?;
    if !valid_thread(thread) || !valid_address(recipient) {
        return None;
    }
    Some(thread.to_string())
}

fn valid_address(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_thread(thread: &str) -> bool {
    thread
        .split_once('@')
        .is_some_and(|(id, to)| valid_address(id) && valid_address(to))
}

fn message_text(payload: &Value) -> String {
    let Some(content) = payload.get("content") else {
        return String::new();
    };
    if let Some(text) = content.as_str() {
        return text.to_string();
    }
    let Some(items) = content.as_array() else {
        return String::new();
    };
    let mut out = String::new();
    for item in items {
        if let Some(text) = item.get("text").and_then(|v| v.as_str()) {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(text);
        }
    }
    out
}

enum CallUsage {
    Observed {
        call: TokenCounts,
        total: Option<TokenCounts>,
        cache: bool,
    },
    Incomplete,
    CacheError,
}

fn call_usage(info: &Value, prev_total: Option<&TokenCounts>) -> CallUsage {
    let last = info.get("last_token_usage");
    let total = info.get("total_token_usage").and_then(read_bucket);
    if let Some(last) = last.and_then(read_bucket) {
        let cache = cache_inconsistent(&last);
        if cache {
            return CallUsage::CacheError;
        }
        return CallUsage::Observed {
            call: last,
            total,
            cache: false,
        };
    }
    if let Some(total) = total {
        if cache_inconsistent(&total) {
            return CallUsage::CacheError;
        }
        let call = match prev_total {
            Some(prev) => delta(&total, prev),
            None => total.clone(),
        };
        return CallUsage::Observed {
            call,
            total: Some(total),
            cache: false,
        };
    }
    CallUsage::Incomplete
}

fn read_bucket(value: &Value) -> Option<TokenCounts> {
    let raw_input = as_u64(value.get("input_tokens"));
    let cached_input = as_u64(value.get("cached_input_tokens"));
    let output = as_u64(value.get("output_tokens"));
    if raw_input.is_none() && cached_input.is_none() && output.is_none() {
        return None;
    }
    let uncached_input = match (raw_input, cached_input) {
        (Some(raw), Some(cached)) if cached <= raw => Some(raw - cached),
        _ => None,
    };
    Some(TokenCounts {
        raw_input,
        cached_input,
        uncached_input,
        output,
    })
}

fn as_u64(value: Option<&Value>) -> Option<u64> {
    value.and_then(|v| {
        v.as_u64()
            .or_else(|| v.as_i64().and_then(|n| u64::try_from(n).ok()))
    })
}

fn cache_inconsistent(bucket: &TokenCounts) -> bool {
    matches!((bucket.raw_input, bucket.cached_input), (Some(raw), Some(cached)) if cached > raw)
}

fn delta(total: &TokenCounts, prev: &TokenCounts) -> TokenCounts {
    TokenCounts {
        raw_input: sub_opt(total.raw_input, prev.raw_input),
        cached_input: sub_opt(total.cached_input, prev.cached_input),
        uncached_input: sub_opt(total.uncached_input, prev.uncached_input),
        output: sub_opt(total.output, prev.output),
    }
}

fn sub_opt(now: Option<u64>, then: Option<u64>) -> Option<u64> {
    match (now, then) {
        (Some(a), Some(b)) => Some(a.saturating_sub(b)),
        (Some(a), None) => Some(a),
        _ => None,
    }
}

#[cfg(test)]
pub mod fixture {
    pub fn human_two_calls() -> String {
        [
            r#"{"timestamp":"2027-01-01T00:00:01Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"hello user prompt"}]}}"#,
            r#"{"timestamp":"2027-01-01T00:00:02Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":10,"cached_input_tokens":4,"output_tokens":3},"total_token_usage":{"input_tokens":10,"cached_input_tokens":4,"output_tokens":3}}}}"#,
            r#"{"timestamp":"2027-01-01T00:00:03Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":20,"cached_input_tokens":6,"output_tokens":4},"total_token_usage":{"input_tokens":30,"cached_input_tokens":10,"output_tokens":7}}}}"#,
            r#"{"timestamp":"2027-01-01T00:00:04Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"t-1"}}"#,
        ]
        .join("\n")
            + "\n"
    }

    pub fn duplicate_and_truncated() -> String {
        let event = r#"{"timestamp":"2027-01-01T00:00:02Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":10,"cached_input_tokens":0,"output_tokens":2},"total_token_usage":{"input_tokens":10,"cached_input_tokens":0,"output_tokens":2}}}}"#;
        format!(
            "{}\n{}\n{}\n{{\"timestamp\":\"2027-01-01T00:00:03Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_complete\"}}}}\n{{\"timestamp\":\"2027-01-01T00:00:04Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\"",
            r#"{"timestamp":"2027-01-01T00:00:01Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"retry please"}]}}"#,
            event,
            event
        )
    }

    pub fn peer_turn() -> String {
        [
            r#"{"timestamp":"2027-01-01T00:00:01Z","type":"event_msg","payload":{"type":"task_started","turn_id":"t-peer","turn_trigger":"queue"}}"#,
            r#"{"timestamp":"2027-01-01T00:00:02Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"StateRoot peer delivery abcdef0123456789abcdef0123456789@aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa for aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\nquestion"}]}}"#,
            r#"{"timestamp":"2027-01-01T00:00:03Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":8,"cached_input_tokens":0,"output_tokens":1},"total_token_usage":{"input_tokens":8,"cached_input_tokens":0,"output_tokens":1}}}}"#,
            r#"{"timestamp":"2027-01-01T00:00:04Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"t-peer"}}"#,
        ]
        .join("\n")
            + "\n"
    }

    pub fn incomplete_event() -> String {
        [
            r#"{"timestamp":"2027-01-01T00:00:01Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"incomplete"}]}}"#,
            r#"{"timestamp":"2027-01-01T00:00:02Z","type":"event_msg","payload":{"type":"token_count","info":{}}}"#,
            r#"{"timestamp":"2027-01-01T00:00:03Z","type":"event_msg","payload":{"type":"task_complete"}}"#,
        ]
        .join("\n")
            + "\n"
    }
}
