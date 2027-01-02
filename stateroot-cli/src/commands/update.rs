//! Auto-update (detect → download → verify → replace) + `stateroot
//! self-update`. The self-replace mechanics are ported from the monorepo's
//! `self_update.rs` (rustup's rename-park trick): park the current exe as
//! `<name>.old`, copy the new binary in, verify, roll back on failure.
//!
//! Guarantees (owner's rules): a user command is NEVER blocked or broken by
//! the updater — the background path swallows every failure into debug
//! logs and always keeps the old binary. The updater NEVER runs on `hook`
//! or `mcp-stdio` paths (enforced in main's dispatch whitelist, tested).
//! Automatic routes (awaited AND detached) NEVER run under the test-harness
//! marker, and NEVER touch a cargo build artifact: the shared eligibility
//! check refuses before any release lookup, download, or worker spawn.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context as _};
use serde_json::{json, Value};

use super::Ctx;

/// Release asset name per platform.
pub const fn asset_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "stateroot-windows-x64.exe"
    } else if cfg!(target_os = "macos") {
        "stateroot-macos-aarch64"
    } else {
        "stateroot-linux-x64"
    }
}

fn cache_path(ctx: &Ctx) -> PathBuf {
    ctx.config_dir.join("update-check.json")
}

/// True inside the test harness: every suite's spawned commands carry the
/// STATEROOT_TEST_CMD_PROBES marker (empty or not). Automatic update
/// machinery must never run there — a background self-replace swaps
/// `target/debug/stateroot` while sibling suites are mid-run, corrupting
/// every later assertion, and an awaited release lookup would turn every
/// fixture command into a live network call. (The update suite unsets the
/// marker deliberately to test this machinery.)
fn in_test_harness() -> bool {
    std::env::var_os("STATEROOT_TEST_CMD_PROBES").is_some()
}

/// Fire a DETACHED `self-update` when the release cache is stale — the
/// automatic, agent-independent update path. Session-boundary hooks (already
/// the slow-work zone) call this: when the check interval has passed, we
/// spawn the updater in the background and return instantly. The hook never
/// blocks, no agent is asked to act, and a lock prevents concurrent workers.
pub fn maybe_spawn_scheduled_update(config_dir: &Path, interval_hours: i64) {
    // Test/CI seam: integration tests drive the real binary against a mock
    // release server and assert exact request counts — the detached worker
    // makes that nondeterministic by design.
    if std::env::var_os("STATEROOT_DISABLE_SCHEDULED_UPDATE").is_some() {
        return;
    }
    if in_test_harness() {
        return;
    }
    if let Ok(worker) = std::env::current_exe() {
        // A cargo build artifact can never be self-replaced — don't spawn a
        // worker just to have it look up a release and refuse.
        if self_replace_refusal(&worker).is_some() {
            return;
        }
        if cloud_owned_executable_refusal(config_dir, &worker).is_some() {
            return;
        }
        spawn_scheduled_update(config_dir, interval_hours, &worker);
    }
}

fn spawn_scheduled_update(config_dir: &Path, interval_hours: i64, worker: &Path) {
    // Gate 1: a fresh cache means a check already happened recently.
    let cache_fresh = std::fs::read_to_string(config_dir.join("update-check.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|cached| {
            cached
                .get("checked_at")
                .and_then(|v| v.as_str())
                .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
                .map(|at| {
                    (chrono::Utc::now() - at.with_timezone(&chrono::Utc)).num_hours()
                        < interval_hours.max(1)
                })
        })
        .unwrap_or(false);
    if cache_fresh {
        return;
    }
    // Gate 2: one worker at a time (lock younger than an hour counts as live).
    let lock = config_dir.join("update-in-progress");
    let lock_live = std::fs::read_to_string(&lock)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|entry| {
            entry
                .get("started_at")
                .and_then(|v| v.as_str())
                .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
                .map(|at| (chrono::Utc::now() - at.with_timezone(&chrono::Utc)).num_hours() < 1)
        })
        .unwrap_or(false);
    if lock_live {
        return;
    }
    let Ok(cwd) = std::env::current_dir() else {
        return;
    };
    let log = config_dir.join("update-scheduled.log");
    let plan = super::detached::DetachPlan {
        args: vec!["self-update".into()],
        setsid: cfg!(unix),
        breakaway: cfg!(windows),
        stdin_null: true,
    };
    let spawned = super::detached::spawn_detached(worker, &plan, &cwd, &log);
    #[cfg(windows)]
    let spawned = match spawned {
        // Some editor jobs prohibit breakaway. Keep the retry windowless.
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
            let plan = super::detached::DetachPlan {
                breakaway: false,
                ..plan
            };
            super::detached::spawn_detached(worker, &plan, &cwd, &log)
        }
        result => result,
    };
    if let Ok(pid) = spawned {
        let entry = serde_json::json!({
            "pid": pid,
            "started_at": chrono::Utc::now().to_rfc3339(),
        });
        let _ = std::fs::write(&lock, format!("{entry}\n"));
    }
}

/// Digest update notice (cache-only, NEVER network): a one-liner when the
/// cached release check knows a newer tag than this binary. The background
/// auto-update refreshes the cache on its own cadence; hooks stay fast and
/// offline. Agents act on what they see — this is the periodic-update nudge.
pub(crate) fn update_notice(config_dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(config_dir.join("update-check.json")).ok()?;
    let cached: Value = serde_json::from_str(&text).ok()?;
    let tag = cached.get("latest_tag").and_then(|v| v.as_str())?;
    if !is_newer(tag) {
        return None;
    }
    Some(format!(
        "**Update available: {tag} — run `stateroot self-update` (it re-arms wiring automatically).**\n\n"
    ))
}

fn api_base() -> String {
    std::env::var("STATEROOT_GITHUB_API_BASE")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "https://api.github.com".into())
}

// ---------------------------------------------------------------------------
// GitHub auth (unauthenticated API calls share a 60/hr per-IP rate limit —
// behind a shared egress that quota is gone in minutes; authenticated calls
// get 5000/hr). Token resolution order: GH_TOKEN env → GITHUB_TOKEN env →
// the stateroot credential store (the Phase-1 device-flow login store,
// `<config>/credentials.json`) → the gh CLI's own hosts.yml.
// ---------------------------------------------------------------------------

/// Resolve a GitHub token for release API + asset calls. `None` is fine —
/// public repos work unauthenticated, just rate-limited.
fn resolve_github_token(ctx: &Ctx) -> Option<String> {
    token_from_env()
        .or_else(|| token_from_store(ctx))
        .or_else(token_from_gh_hosts)
}

fn token_from_env() -> Option<String> {
    for var in ["GH_TOKEN", "GITHUB_TOKEN"] {
        if let Ok(value) = std::env::var(var) {
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

fn token_from_store(ctx: &Ctx) -> Option<String> {
    let text = std::fs::read_to_string(ctx.config_dir.join("credentials.json")).ok()?;
    parse_store_token(&text)
}

/// Lenient reader for the login credential store: a `github` object or flat
/// keys, any of the common token field names.
fn parse_store_token(text: &str) -> Option<String> {
    let value: Value = serde_json::from_str(text).ok()?;
    for obj in [value.get("github"), Some(&value)].into_iter().flatten() {
        for key in ["oauth_token", "access_token", "github_token", "token"] {
            if let Some(token) = obj
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|t| !t.is_empty())
            {
                return Some(token.to_string());
            }
        }
    }
    None
}

fn token_from_gh_hosts() -> Option<String> {
    let home = stateroot_core::harness_install::home_dir().ok()?;
    let text = std::fs::read_to_string(home.join(".config/gh/hosts.yml")).ok()?;
    parse_gh_hosts_token(&text)
}

/// Lenient `~/.config/gh/hosts.yml` parse — line-based, tolerant of
/// indentation and quotes (it is the user's own credential file, not a
/// schema we control).
fn parse_gh_hosts_token(text: &str) -> Option<String> {
    for line in text.lines() {
        if let Some(rest) = line.trim().strip_prefix("oauth_token:") {
            let token = rest.trim().trim_matches(|c| c == '"' || c == '\'');
            if !token.is_empty() {
                return Some(token.to_string());
            }
        }
    }
    None
}

/// GET against the GitHub API with the CLI's standard headers and a bearer
/// token when one resolved.
fn github_get(
    client: &reqwest::Client,
    url: &str,
    token: Option<&str>,
    accept: &str,
) -> reqwest::RequestBuilder {
    let mut req = client
        .get(url)
        .header("Accept", accept)
        .header("User-Agent", "stateroot-cli");
    if let Some(token) = token {
        req = req.bearer_auth(token);
    }
    req
}

/// True when auto-update is disabled (config off or env opt-out).
pub fn disabled(ctx: &Ctx) -> bool {
    if std::env::var("STATEROOT_NO_AUTO_UPDATE")
        .ok()
        .map(|v| matches!(v.trim(), "1" | "true" | "yes"))
        .unwrap_or(false)
    {
        return true;
    }
    !ctx.config.update.enabled
}

/// Parse `v1.2.3` / `1.2.3` into a comparable tuple (None when not semver).
pub fn parse_semver(tag: &str) -> Option<(u64, u64, u64)> {
    let trimmed = tag.trim().trim_start_matches('v');
    let mut parts = trimmed.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

/// Normalize a user-supplied release tag.
///
/// `nightly` (any case) is the rolling preview. A three-part semver with or
/// without a `v` prefix becomes `vMAJOR.MINOR.PATCH`. Other names are kept
/// as typed (trimmed) so unusual tags still resolve.
pub fn normalize_release_tag(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("nightly") {
        return "nightly".into();
    }
    if let Some((major, minor, patch)) = parse_semver(trimmed) {
        return format!("v{major}.{minor}.{patch}");
    }
    trimmed.to_string()
}

/// Rolling preview GitHub tag (`nightly`).
pub fn is_rolling_preview_tag(tag: &str) -> bool {
    tag.eq_ignore_ascii_case("nightly")
}

fn release_api_url(repo: &str, tag: Option<&str>) -> String {
    match tag {
        None => format!("{}/repos/{repo}/releases/latest", api_base()),
        Some(tag) => format!("{}/repos/{repo}/releases/tags/{tag}", api_base()),
    }
}

fn assets_from_body(body: &Value, authenticated: bool) -> Option<ReleaseInfo> {
    let tag = body.get("tag_name").and_then(|v| v.as_str())?.to_string();
    let assets = body.get("assets").and_then(|v| v.as_array())?;
    let mut asset_url = None;
    let mut checksums_url = None;
    let mut extension_manifest_url = None;
    let mut extension_vsix_url = None;
    let mut extension_vsix_name = None;
    for asset in assets {
        let name = asset.get("name").and_then(|v| v.as_str()).unwrap_or("");
        // Public downloads do not consume REST API quota. Keep API assets
        // for authenticated/private releases and older API-only records.
        let (preferred, fallback) = if authenticated {
            ("url", "browser_download_url")
        } else {
            ("browser_download_url", "url")
        };
        let url = asset
            .get(preferred)
            .and_then(|v| v.as_str())
            .or_else(|| asset.get(fallback).and_then(|v| v.as_str()))
            .unwrap_or("");
        if name == asset_name() {
            asset_url = Some(url.to_string());
        } else if name == "checksums.txt" {
            checksums_url = Some(url.to_string());
        } else if name == "stateroot-extension.json" {
            extension_manifest_url = Some(url.to_string());
        } else if name.starts_with("stateroot-vscode-") && name.ends_with(".vsix") {
            extension_vsix_url = Some(url.to_string());
            extension_vsix_name = Some(name.to_string());
        }
    }
    Some(ReleaseInfo {
        tag,
        name: body
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        asset_url: asset_url?,
        checksums_url: checksums_url?,
        extension_manifest_url,
        extension_vsix_url,
        extension_vsix_name,
    })
}

/// One release the updater can act on.
#[derive(Debug, Clone)]
pub struct ReleaseInfo {
    /// Release tag (e.g. `v0.2.0`).
    pub tag: String,
    /// Release display name (the nightly carries the dev version here:
    /// `StateRoot 0.1.10-dev.125 (rolling preview)`).
    pub name: String,
    /// Download URL of the platform asset.
    pub asset_url: String,
    /// Download URL of `checksums.txt`.
    pub checksums_url: String,
    /// Download URL of `stateroot-extension.json` when the release carries one.
    pub extension_manifest_url: Option<String>,
    /// Download URL of the verified VSIX when the release carries one.
    pub extension_vsix_url: Option<String>,
    /// Filename of the verified VSIX asset.
    pub extension_vsix_name: Option<String>,
}

fn extension_from_cache(cached: &Value) -> (Option<String>, Option<String>, Option<String>) {
    (
        cached
            .get("extension_manifest_url")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        cached
            .get("extension_vsix_url")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        cached
            .get("extension_vsix_name")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    )
}

fn cache_knows_extension(cached: &Value) -> bool {
    cached.get("extension_manifest_url").is_some()
        || cached
            .get("extension_absent")
            .and_then(Value::as_bool)
            .unwrap_or(false)
}

fn cache_json(info: &ReleaseInfo, extra: Value) -> Value {
    let mut body = json!({
        "latest_tag": info.tag,
        "name": info.name,
        "asset_url": info.asset_url,
        "checksums_url": info.checksums_url,
        "extension_absent": info.extension_manifest_url.is_none(),
    });
    if let Some(url) = &info.extension_manifest_url {
        body["extension_manifest_url"] = json!(url);
    }
    if let Some(url) = &info.extension_vsix_url {
        body["extension_vsix_url"] = json!(url);
    }
    if let Some(name) = &info.extension_vsix_name {
        body["extension_vsix_name"] = json!(name);
    }
    if let Value::Object(map) = extra {
        if let Value::Object(body_map) = &mut body {
            body_map.extend(map);
        }
    }
    body
}

/// Check for a newer release. Background checks honor the cache (at most one
/// network call per `check_interval_hours`); an explicit caller can force a
/// fresh lookup. Returns None on any failure or when the repo is a placeholder.
pub async fn check_latest(ctx: &Ctx, force: bool) -> Option<ReleaseInfo> {
    let repo = ctx.config.update.repo.trim();
    if repo.is_empty() || repo.contains("OWNER") || repo.contains("placeholder") {
        // Placeholder default: no public repo yet — honest silence.
        return None;
    }
    let interval = ctx.config.update.check_interval_hours.max(1);
    if !force {
        if let Ok(text) = std::fs::read_to_string(cache_path(ctx)) {
            if let Ok(cached) = serde_json::from_str::<Value>(&text) {
                let fresh = cached
                    .get("checked_at")
                    .and_then(|v| v.as_str())
                    .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
                    .map(|at| {
                        (chrono::Utc::now() - at.with_timezone(&chrono::Utc)).num_hours() < interval
                    })
                    .unwrap_or(false);
                if fresh && cache_knows_extension(&cached) {
                    let tag = cached.get("latest_tag").and_then(|v| v.as_str())?;
                    let asset_url = cached.get("asset_url").and_then(|v| v.as_str())?;
                    let checksums_url = cached.get("checksums_url").and_then(|v| v.as_str())?;
                    let (extension_manifest_url, extension_vsix_url, extension_vsix_name) =
                        extension_from_cache(&cached);
                    return Some(ReleaseInfo {
                        tag: tag.into(),
                        name: String::new(),
                        asset_url: asset_url.into(),
                        checksums_url: checksums_url.into(),
                        extension_manifest_url,
                        extension_vsix_url,
                        extension_vsix_name,
                    });
                }
            }
        }
    }

    let info = fetch_release(ctx, None).await.ok()?;
    cache_latest(ctx, &info);
    Some(info)
}

fn cache_latest(ctx: &Ctx, info: &ReleaseInfo) {
    // Always record the check timestamp so a missing platform asset does not
    // re-hit the network on every invocation within the interval.
    let _ = std::fs::create_dir_all(&ctx.config_dir);
    let _ = std::fs::write(
        cache_path(ctx),
        cache_json(
            info,
            json!({ "checked_at": stateroot_core::local_store::now_rfc3339() }),
        )
        .to_string(),
    );
}

/// Fetch one GitHub release by tag (`nightly`, `v0.1.2`, …). Never writes the
/// production `update-check.json` cache.
pub async fn fetch_tagged_release(ctx: &Ctx, tag: &str) -> anyhow::Result<ReleaseInfo> {
    let tag = normalize_release_tag(tag);
    anyhow::ensure!(!tag.is_empty(), "release tag must not be empty");
    fetch_release(ctx, Some(&tag)).await
}

/// Shared lookup for production, explicit tags and background updates.
async fn fetch_release(ctx: &Ctx, tag: Option<&str>) -> anyhow::Result<ReleaseInfo> {
    let repo = ctx.config.update.repo.trim();
    if repo.is_empty() || repo.contains("OWNER") || repo.contains("placeholder") {
        anyhow::bail!("could not check for updates (no public release repo configured yet)");
    }
    let label = tag.unwrap_or("latest");
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(8))
        .build()?;
    let token = resolve_github_token(ctx);
    let url = release_api_url(repo, tag);
    let resp = github_get(
        &client,
        &url,
        token.as_deref(),
        "application/vnd.github+json",
    )
    .send()
    .await
    .with_context(|| format!("requesting {url}"))?;
    let status = resp.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        anyhow::bail!("no GitHub release `{label}`");
    }
    if !status.is_success() {
        let remaining = resp.headers().get("x-ratelimit-remaining").cloned();
        let reset = resp.headers().get("x-ratelimit-reset").cloned();
        let retry = resp.headers().get("retry-after").cloned();
        let body = resp.text().await.unwrap_or_default();
        let body = body.trim();
        let limited = status == reqwest::StatusCode::TOO_MANY_REQUESTS
            || (status == reqwest::StatusCode::FORBIDDEN
                && (remaining.as_ref().is_some_and(|v| v == "0")
                    || body.to_ascii_lowercase().contains("rate limit")));
        if limited {
            // One public, unauthenticated fallback, not a retry loop. The
            // publisher supplies the real nightly name/version and assets;
            // never guess those or silently use stale cached metadata.
            match fetch_public_release(&client, repo, tag).await {
                Ok(info) => return Ok(info),
                Err(error) => {
                    let timing = retry
                        .as_ref()
                        .and_then(|v| v.to_str().ok())
                        .map(|v| format!(" Retry after {v} seconds."))
                        .or_else(|| {
                            reset
                                .as_ref()
                                .and_then(|v| v.to_str().ok())
                                .map(|v| format!(" Rate limit resets at Unix time {v}."))
                        })
                        .unwrap_or_default();
                    anyhow::bail!(
                        "release lookup for `{label}` failed (HTTP {status}): GitHub API rate limit; \
                         public release metadata unavailable: {error}.{timing} \
                         Set GH_TOKEN (PowerShell: $env:GH_TOKEN = gh auth token --hostname github.com) \
                         or retry after the rate limit resets."
                    );
                }
            }
        }
        let detail: String = body.chars().take(300).collect();
        anyhow::bail!("release lookup for `{label}` failed (HTTP {status}): {detail}");
    }
    let body: Value = resp.json().await.context("parsing GitHub release JSON")?;
    assets_from_body(&body, token.is_some())
        .ok_or_else(|| anyhow!("release `{label}` has no {} + checksums.txt", asset_name()))
}

async fn fetch_public_release(
    client: &reqwest::Client,
    repo: &str,
    tag: Option<&str>,
) -> anyhow::Result<ReleaseInfo> {
    // The existing API override keeps both lookup paths on the local fixture
    // server during tests. Production public assets live on github.com.
    let api = api_base();
    let base = if api == "https://api.github.com" {
        "https://github.com".into()
    } else {
        api
    };
    let release = tag
        .map(|tag| format!("download/{tag}"))
        .unwrap_or_else(|| "latest/download".into());
    let response = client
        .get(format!(
            "{base}/{repo}/releases/{release}/stateroot-release.json"
        ))
        .header("User-Agent", "stateroot-cli")
        .send()
        .await?
        .error_for_status()?;
    let body: Value = response
        .json()
        .await
        .context("parsing public release metadata")?;
    let info = assets_from_body(&body, false).ok_or_else(|| {
        anyhow!(
            "public release metadata lacks {} + checksums.txt",
            asset_name()
        )
    })?;
    if let Some(tag) = tag {
        anyhow::ensure!(info.tag == tag, "public release tag does not match `{tag}`");
    } else {
        anyhow::ensure!(
            parse_semver(&info.tag).is_some(),
            "public latest release tag is not a version"
        );
    }
    if is_rolling_preview_tag(&info.tag) {
        anyhow::ensure!(
            dev_update_order("0.0.0-dev.0", &info.name).is_some(),
            "public nightly metadata has no comparable build version"
        );
    }
    Ok(info)
}

/// The running binary's version. The env override exists so integration
/// tests can pose as a nightly or a prod build without recompiling.
fn running_version() -> String {
    std::env::var("STATEROOT_TEST_BUILD_VERSION")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| crate::cli::BUILD_VERSION.to_string())
}

/// True when the running binary is a dev/nightly build (`0.1.9-dev.122`).
/// Detected from BUILD_VERSION — the binary's true identity (git-describe
/// suffix); CURRENT_VERSION (CARGO_PKG_VERSION) is always plain `0.1.x` and
/// would hide the channel. Local builds report `-dev.local`.
pub fn current_is_dev() -> bool {
    running_version().contains("-dev.")
}

/// Parse a dev-build version (`0.1.9-dev.122`) into (base, counter).
/// Tolerant of prefixes (`stateroot 0.1.9-dev.122`) and suffixes (release
/// names like `StateRoot 0.1.10-dev.125 (rolling preview)`): scans tokens
/// for one carrying `-dev.`. A non-numeric counter (local builds report
/// `-dev.local`) parses as counter 0: any numbered build of the same base
/// is newer, and the base compare still works.
pub fn parse_dev_version(text: &str) -> Option<((u64, u64, u64), u64)> {
    for token in text.split_whitespace() {
        let Some(pos) = token.find("-dev.") else {
            continue;
        };
        let base_text: String = token[..pos]
            .chars()
            .skip_while(|c| !c.is_ascii_digit())
            .collect();
        let counter_text: String = token[pos + 5..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        let counter = if counter_text.is_empty() {
            0 // non-numeric counter (e.g. `-dev.local`): orders before numbered builds
        } else {
            match counter_text.parse::<u64>() {
                Ok(counter) => counter,
                Err(_) => continue,
            }
        };
        if let Some(base) = parse_semver(&base_text) {
            return Some((base, counter));
        }
    }
    None
}

/// True when `latest` is a newer version than `current`, compared by base
/// version only. A dev build is *ahead* of its base release, so
/// `0.1.9-dev.122` vs `v0.1.9` is NOT an upgrade path (and must never
/// downgrade) — while `v0.1.10` genuinely is one.
pub fn is_newer_than(current: &str, latest: &str) -> bool {
    let current_base = parse_dev_version(current)
        .map(|(base, _)| base)
        .or_else(|| parse_semver(current));
    let latest_base = parse_semver(latest.trim_start_matches('v'));
    match (current_base, latest_base) {
        (Some(current), Some(latest)) => latest > current,
        _ => false,
    }
}

/// True when `latest` is a newer version than the running binary.
pub fn is_newer(latest: &str) -> bool {
    is_newer_than(&running_version(), latest)
}

/// Order a dev build against the nightly release's dev version (carried in
/// its display name). None when either side is unparseable — callers stay
/// honest and do nothing rather than guess.
pub fn dev_update_order(current: &str, release_name: &str) -> Option<std::cmp::Ordering> {
    let current = parse_dev_version(current)?;
    let nightly = parse_dev_version(release_name)?;
    Some(current.cmp(&nightly))
}

/// Look up a sha256sum-format entry (`<hash>  <filename>` or `hash *filename`).
pub fn checksum_for(checksums_text: &str, filename: &str) -> Option<String> {
    checksums_text.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        (name == filename).then(|| hash.to_string())
    })
}

/// Download the asset + checksums.txt and verify the sha256. Returns the
/// verified temp file path; on failure nothing is written to the install
/// path (callers keep the old binary).
pub async fn download_verified(
    ctx: &Ctx,
    asset_url: &str,
    checksums_url: &str,
) -> anyhow::Result<PathBuf> {
    let tmp = ctx
        .config_dir
        .join(format!("update-download-{}", std::process::id()));
    download_verified_asset(ctx, asset_url, checksums_url, asset_name(), &tmp).await?;
    Ok(tmp)
}

/// Download one named release asset, verify it against `checksums.txt`, and
/// write it to `dest`.
pub async fn download_verified_asset(
    ctx: &Ctx,
    asset_url: &str,
    checksums_url: &str,
    filename: &str,
    dest: &Path,
) -> anyhow::Result<()> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()?;
    let token = resolve_github_token(ctx);
    // API asset URLs require `Accept: application/octet-stream` to return
    // the bytes (otherwise they answer JSON metadata); the bearer token
    // keeps downloads working when the unauthenticated quota is gone.
    let asset = github_get(
        &client,
        asset_url,
        token.as_deref(),
        "application/octet-stream",
    )
    .send()
    .await?;
    if !asset.status().is_success() {
        anyhow::bail!("asset download failed (HTTP {})", asset.status());
    }
    let bytes = asset.bytes().await?;
    let checksums = github_get(
        &client,
        checksums_url,
        token.as_deref(),
        "application/octet-stream",
    )
    .send()
    .await?;
    if !checksums.status().is_success() {
        anyhow::bail!(
            "checksums.txt download failed (HTTP {})",
            checksums.status()
        );
    }
    let checksums_text = checksums.text().await?;
    let expected = checksum_for(&checksums_text, filename)
        .ok_or_else(|| anyhow!("checksums.txt has no entry for {filename}"))?;
    use sha2::Digest as _;
    let actual = format!("{:x}", sha2::Sha256::digest(&bytes));
    anyhow::ensure!(
        actual == expected,
        "checksum mismatch for {filename} (expected {expected}, got {actual})"
    );
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(dest, &bytes)?;
    Ok(())
}

/// Download the asset + checksums.txt, verify the sha256, and self-replace.
/// An ineligible executable (cargo build artifact) is refused BEFORE any
/// request or temp file. On ANY failure the old binary stays in place (the
/// self-replace rolls back internally; download failures never touch the
/// install).
pub async fn download_and_install(ctx: &Ctx, info: &ReleaseInfo) -> anyhow::Result<PathBuf> {
    download_and_install_quiet(ctx, info, false).await
}

/// True when the running executable is a cargo build artifact (`target/debug`
/// or `target/release`). The updater must NEVER self-replace those: they are
/// development surfaces, and replacing one mid-gate corrupts every test that
/// spawns it. (The red-green farce of 2026-09-03/04: auto-update ate the
/// binary under test and every sweep measured a different build.)
fn is_cargo_build_artifact(exe: &Path) -> bool {
    let conventional = exe.components().any(|c| c.as_os_str() == "target")
        && exe
            .components()
            .any(|c| c.as_os_str() == "debug" || c.as_os_str() == "release");
    conventional
        || exe.ancestors().any(|directory| {
            directory
                .file_name()
                .is_some_and(|name| name == "debug" || name == "release")
                && directory.join(".fingerprint").is_dir()
                && directory.join("deps").is_dir()
        })
}

/// The single executable-installation admission check, shared by every
/// update route: a cargo build artifact is a development surface, never an
/// update target. Returns the actionable refusal message when ineligible.
fn self_replace_refusal(exe: &Path) -> Option<String> {
    is_cargo_build_artifact(exe).then(|| {
        format!(
            "refusing to self-replace a cargo build artifact ({}) — install it first",
            exe.display()
        )
    })
}

fn same_executable_path(recorded: &str, target: &Path) -> bool {
    let recorded = recorded.trim().trim_matches('"');
    if recorded.is_empty() {
        return false;
    }
    if recorded == target.display().to_string() {
        return true;
    }
    match (
        std::fs::canonicalize(recorded),
        std::fs::canonicalize(target),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Replacing the executable of a configured Cloud-owned continuity service
/// would take over that service even without re-registration. Cloud ownership
/// comes only from the persisted `+cloud` marker; the path check merely limits
/// the refusal to the recorded service executable (standalone binaries at
/// other paths may still update their own bytes, with rearm skipped).
fn cloud_owned_executable_refusal(config_dir: &Path, target: &Path) -> Option<String> {
    let mut recorded_match = stateroot_core::continuity::cloud_service_executables(config_dir)
        .any(|path| same_executable_path(&path, target));
    if !recorded_match && stateroot_core::continuity::durable_cloud_owner(config_dir) {
        let owner_exe = stateroot_core::continuity::read_continuity_owner(config_dir)
            .map(|record| record.exe)
            .unwrap_or_default();
        let registration_exe = stateroot_core::continuity::read_service_registration(config_dir)
            .map(|record| record.exe)
            .unwrap_or_default();
        let heartbeat_exe = stateroot_core::continuity::read_service_heartbeat(config_dir)
            .map(|record| record.exe)
            .unwrap_or_default();
        recorded_match = [&owner_exe, &registration_exe, &heartbeat_exe]
            .into_iter()
            .any(|path| same_executable_path(path, target));
    }
    recorded_match.then(|| {
        if stateroot_core::continuity::cloud_marker_owned(config_dir) {
            format!(
                "refusing to self-replace the Cloud-owned (+cloud marker) continuity service executable ({}) — run `stateroot service install` explicitly to migrate",
                target.display()
            )
        } else {
            format!(
                "refusing to self-replace the Cloud-owned (durable owner record) continuity service executable ({}) — recover with the Cloud distribution, or run `stateroot service install` explicitly to migrate",
                target.display()
            )
        }
    })
}

/// [`download_and_install`] with a quiet switch for the background path
/// (no install output, failures only traced).
pub async fn download_and_install_quiet(
    ctx: &Ctx,
    info: &ReleaseInfo,
    quiet: bool,
) -> anyhow::Result<PathBuf> {
    let current_exe = std::env::current_exe().context("resolving current exe")?;
    // Admission precedes the network: a forbidden installation is refused
    // before any asset/checksum request or download temp file.
    if let Some(message) = self_replace_refusal(&current_exe) {
        if quiet {
            tracing::warn!("{message}");
        } else {
            note_update(&message);
        }
        return Ok(current_exe);
    }
    if let Some(message) = cloud_owned_executable_refusal(&ctx.config_dir, &current_exe) {
        if quiet {
            tracing::warn!("{message}");
        } else {
            note_update(&message);
        }
        return Ok(current_exe);
    }
    let tmp = download_verified(ctx, &info.asset_url, &info.checksums_url).await?;
    let outcome = self_replace(&ctx.config_dir, &current_exe, &tmp, &info.tag)?;
    let _ = std::fs::remove_file(&tmp);
    let detail = match &outcome.old_version {
        Some(old) if old != &outcome.new_version => format!("{old} → {}", outcome.new_version),
        _ => outcome.new_version.clone(),
    };
    let message = format!(
        "updated to {} ({detail}) at {}",
        info.tag,
        outcome.installed_path.display()
    );
    if quiet {
        tracing::info!("{message}");
    } else {
        note_update(&message);
    }
    rearm_install(&ctx.config_dir, &outcome.installed_path, quiet);
    Ok(outcome.installed_path)
}

/// A successful update re-arms harness wiring with the NEW binary: hook
/// formats, plugins, and MCP registrations go stale across versions (the
/// 0.1.1 hooks.json incident — the binary moved on, the wiring never
/// migrated). Best-effort: a failed re-arm never fails the update. A
/// configured Cloud-owned continuity service makes the standalone rearm a
/// no-op so shared service ownership, settings and data stay untouched.
fn rearm_install(config_dir: &Path, installed: &Path, quiet: bool) {
    if std::env::var_os("STATEROOT_SKIP_REARM").is_some()
        || std::env::var("STATEROOT_INSTALL_VIA").ok().as_deref() == Some("extension")
    {
        return;
    }
    if super::service::protected_service(config_dir) {
        let assessment = super::service::ownership_assessment(config_dir);
        let message = if assessment.marker_cloud {
            "Cloud-owned (+cloud marker) continuity service detected — updated binary without standalone install/rearm; service, registration, heartbeat and settings left unchanged (run `stateroot service install` explicitly to migrate)".to_string()
        } else {
            format!(
                "{} detected — updated binary without standalone install/rearm; service, registration, heartbeat and settings left unchanged. {}",
                if assessment.cloud {
                    "Cloud-owned (durable owner record)"
                } else {
                    "Unknown continuity service ownership"
                },
                assessment.recovery
            )
        };
        if quiet {
            tracing::info!("{message}");
        } else {
            note_update(&message);
        }
        return;
    }
    let mut cmd = std::process::Command::new(installed);
    cmd.arg("install").env("STATEROOT_NO_AUTO_UPDATE", "1");
    if std::env::var_os("STATEROOT_INSTALL_VIA").is_none() {
        cmd.env("STATEROOT_INSTALL_VIA", "self_update");
    }
    #[cfg(windows)]
    {
        use std::io::IsTerminal as _;
        if quiet || (!std::io::stdout().is_terminal() && !std::io::stderr().is_terminal()) {
            super::detached::hide_console(&mut cmd);
            cmd.stdin(std::process::Stdio::null());
        }
    }
    let result = if quiet {
        cmd.output().map(|o| o.status.success())
    } else {
        cmd.status().map(|s| s.success())
    };
    match result {
        Ok(true) => {
            if !quiet {
                note_update("harness wiring re-armed (`stateroot install`)");
            }
        }
        _ => {
            let message = "warning: could not re-run `stateroot install` — run it manually to refresh harness wiring";
            if quiet {
                tracing::warn!("{message}");
            } else {
                note_update(message);
            }
        }
    }
}

fn note_update(message: &str) {
    println!("stateroot self-update: {message}");
}

fn nightly_cache_path(ctx: &Ctx) -> PathBuf {
    ctx.config_dir.join("update-check-nightly.json")
}

/// Nightly-channel check with the same cache discipline as [`check_latest`].
/// The rolling preview's display name carries the dev version, so the cache
/// persists it for comparison.
async fn check_nightly(ctx: &Ctx, force: bool) -> Option<ReleaseInfo> {
    let interval = ctx.config.update.check_interval_hours.max(1);
    if !force {
        if let Ok(text) = std::fs::read_to_string(nightly_cache_path(ctx)) {
            if let Ok(cached) = serde_json::from_str::<Value>(&text) {
                let fresh = cached
                    .get("checked_at")
                    .and_then(|v| v.as_str())
                    .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
                    .map(|at| {
                        (chrono::Utc::now() - at.with_timezone(&chrono::Utc)).num_hours() < interval
                    })
                    .unwrap_or(false);
                if fresh && cache_knows_extension(&cached) {
                    let name = cached.get("name").and_then(|v| v.as_str())?;
                    let asset_url = cached.get("asset_url").and_then(|v| v.as_str())?;
                    let checksums_url = cached.get("checksums_url").and_then(|v| v.as_str())?;
                    let (extension_manifest_url, extension_vsix_url, extension_vsix_name) =
                        extension_from_cache(&cached);
                    return Some(ReleaseInfo {
                        tag: "nightly".into(),
                        name: name.into(),
                        asset_url: asset_url.into(),
                        checksums_url: checksums_url.into(),
                        extension_manifest_url,
                        extension_vsix_url,
                        extension_vsix_name,
                    });
                }
            }
        }
    }
    let info = fetch_tagged_release(ctx, "nightly").await.ok()?;
    let _ = std::fs::create_dir_all(&ctx.config_dir);
    let _ = std::fs::write(
        nightly_cache_path(ctx),
        serde_json::to_string_pretty(&cache_json(
            &info,
            json!({ "checked_at": stateroot_core::local_store::now_rfc3339() }),
        ))
        .ok()?,
    );
    Some(info)
}

/// Channel-strict release lookup used by editor reconciliation: a production
/// build follows `/releases/latest`; a dev/nightly build follows `nightly`.
pub async fn selected_channel_release(ctx: &Ctx, force: bool) -> Option<ReleaseInfo> {
    if current_is_dev() {
        check_nightly(ctx, force).await
    } else {
        check_latest(ctx, force).await
    }
}

/// Background entry point (post-dispatch, whitelisted commands only):
/// silent on every failure; never blocks past short timeouts. Never runs
/// under the test-harness marker, and never from a cargo build artifact
/// (both return before any release lookup).
///
/// Channel-strict by law: a dev/nightly build tracks ONLY the rolling
/// preview — a newer production base release must never be installed over
/// it silently (a local/nightly install of the next version's work was
/// reverted to the current prod release on the first `init` of the day).
pub async fn maybe_auto_update(ctx: &Ctx) {
    // The test-harness marker suppresses every automatic route — the awaited
    // one included; dedicated updater tests release it explicitly.
    if disabled(ctx) || in_test_harness() {
        return;
    }
    // Automatic maintenance never touches a cargo build artifact — return
    // before any release lookup. Explicit `self-update` keeps its own path:
    // it still inspects metadata on demand.
    if let Ok(exe) = std::env::current_exe() {
        if self_replace_refusal(&exe).is_some()
            || cloud_owned_executable_refusal(&ctx.config_dir, &exe).is_some()
        {
            return;
        }
    }
    if current_is_dev() {
        let Some(info) = check_nightly(ctx, false).await else {
            return;
        };
        match dev_update_order(&running_version(), &info.name) {
            Some(std::cmp::Ordering::Less) => {
                let _ = download_and_install_quiet(ctx, &info, true).await;
            }
            Some(_) => {
                super::editor_extensions::reconcile_after_current_cli(ctx).await;
            }
            None => {}
        }
    } else {
        let Some(info) = check_latest(ctx, false).await else {
            return;
        };
        if is_newer(&info.tag) {
            let _ = download_and_install_quiet(ctx, &info, true).await;
        } else {
            super::editor_extensions::reconcile_after_current_cli(ctx).await;
        }
    }
}

/// `stateroot self-update [--check] [--tag nightly|v0.1.2]`.
///
/// Channel stickiness: plain `self-update` follows the running binary's
/// channel — a dev build tracks the rolling preview (`nightly`), a release
/// build tracks the latest production release. `--tag` always wins and
/// switches channels explicitly. A dev build is also *offered* a genuinely
/// newer production release (base-version compare), never downgraded to
/// its own base.
pub async fn self_update(ctx: &Ctx, check_only: bool, tag: Option<&str>) -> anyhow::Result<()> {
    if disabled(ctx) {
        println!("auto-update is disabled ([update] enabled = false or STATEROOT_NO_AUTO_UPDATE)");
        return Ok(());
    }
    let explicit = tag.is_some();
    let follow_nightly = !explicit && current_is_dev();
    let info = if let Some(tag) = tag {
        fetch_tagged_release(ctx, tag).await?
    } else if follow_nightly {
        // Mirror the production branch's graceful no-repo behavior.
        let repo = ctx.config.update.repo.trim();
        if repo.is_empty() || repo.contains("OWNER") || repo.contains("placeholder") {
            println!("could not check for updates (no public release repo configured yet)");
            return Ok(());
        }
        fetch_tagged_release(ctx, "nightly").await?
    } else {
        // A user explicitly asked to check or update. Never report stale
        // cached release metadata as the current production release.
        let repo = ctx.config.update.repo.trim();
        if repo.is_empty() || repo.contains("OWNER") || repo.contains("placeholder") {
            println!("could not check for updates (no public release repo configured yet)");
            return Ok(());
        }
        let info = fetch_release(ctx, None).await?;
        cache_latest(ctx, &info);
        info
    };
    let current = running_version();
    let channel = if is_rolling_preview_tag(&info.tag) {
        "rolling preview"
    } else {
        "production"
    };
    println!("current:  {current}");
    println!(
        "release:  {} ({channel}){}",
        info.tag,
        if follow_nightly {
            " — followed because this build is a dev variant"
        } else {
            ""
        }
    );
    if check_only {
        if explicit {
            println!(
                "run `stateroot self-update --tag {}` to install it",
                info.tag
            );
        } else if follow_nightly {
            match dev_update_order(&current, &info.name) {
                Some(std::cmp::Ordering::Less) => println!(
                    "a newer rolling preview is available — run `stateroot self-update` to install it"
                ),
                Some(_) => println!("already ahead of the rolling preview"),
                None => println!(
                    "could not compare nightly versions — `stateroot self-update --tag nightly` forces a reinstall"
                ),
            }
        } else if is_newer(&info.tag) {
            println!("an update is available — run `stateroot self-update` to install it");
        } else {
            println!("already on the latest production release");
        }
        return Ok(());
    }
    if !explicit {
        if follow_nightly {
            match dev_update_order(&current, &info.name) {
                Some(std::cmp::Ordering::Less) => {}
                Some(_) => {
                    println!("already ahead of the rolling preview");
                    return Ok(());
                }
                None => {
                    println!(
                        "could not compare nightly versions — `stateroot self-update --tag nightly` forces a reinstall"
                    );
                    return Ok(());
                }
            }
        } else if !is_newer(&info.tag) {
            println!("already on the latest production release");
            return Ok(());
        }
    }
    download_and_install(ctx, &info).await.map(|_| ())
}

// ---------------------------------------------------------------------------
// self-replace (ported from the monorepo's self_update.rs — rename-park)
// ---------------------------------------------------------------------------

/// What a successful self-update did.
#[derive(Debug)]
pub struct SelfUpdateOutcome {
    /// Version line of the replaced binary (fingerprinted before the swap).
    pub old_version: Option<String>,
    /// Version line of the freshly installed binary.
    pub new_version: String,
    /// Where the new binary now lives (the original exe path).
    pub installed_path: PathBuf,
}

/// Crash journal for the swap (`<config>/update-journal.json`). It lives in
/// the global config home because self-update runs outside any project — a
/// leftover `in_progress` journal means the process died between parking the
/// old binary and verifying the new one, and `stateroot doctor` surfaces it.
pub fn update_journal_path(config_dir: &Path) -> PathBuf {
    config_dir.join("update-journal.json")
}

/// Best-effort by contract: a read-only config dir must never block or break
/// the update itself (the rollback machinery protects the binary either way).
fn journal_update(config_dir: &Path, from_version: &str, to_version: &str) {
    let entry = json!({
        "from_version": from_version,
        "to_version": to_version,
        "started_at": stateroot_core::local_store::now_rfc3339(),
        "status": "in_progress",
    });
    if let Err(err) =
        stateroot_core::safe_io::atomic_replace_json(&update_journal_path(config_dir), &entry)
    {
        tracing::warn!("could not write the update journal: {err}");
    }
}

/// Rewrite the journal as a completed rollback: the swap failed cleanly and
/// the previous binary is back, so the record stays visible without
/// impersonating a mid-swap crash.
fn journal_mark_rolled_back(config_dir: &Path) {
    let path = update_journal_path(config_dir);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    let Ok(mut journal) = serde_json::from_str::<Value>(&text) else {
        return;
    };
    journal["status"] = json!("rolled_back");
    journal["finished_at"] = json!(stateroot_core::local_store::now_rfc3339());
    let _ = stateroot_core::safe_io::atomic_replace_json(&path, &journal);
}

fn journal_clear(config_dir: &Path) {
    let _ = std::fs::remove_file(update_journal_path(config_dir));
}

/// Fail-closed identity check on the binary about to be replaced: it must
/// answer `--version` with a `stateroot ` line. Anything else (a foreign
/// tool renamed into place, a wrapper script, a corrupt install) is left
/// completely untouched.
fn fingerprint_current_exe(current_exe: &Path) -> anyhow::Result<String> {
    match verify_binary(current_exe) {
        Ok(line) if line.starts_with("stateroot ") => Ok(line),
        Ok(line) => anyhow::bail!(
            "refusing to replace {} — `--version` answered `{line}`, not a stateroot binary",
            current_exe.display()
        ),
        Err(err) => anyhow::bail!(
            "refusing to replace {} — the current binary does not answer `--version` ({err})",
            current_exe.display()
        ),
    }
}

/// True when the freshly installed binary's version line matches the tag we
/// set out to install. Non-semver tags (`nightly`) carry no version to
/// confirm against — a successful readback is confirmation enough.
fn version_confirms_tag(version_line: &str, tag: &str) -> bool {
    let Some(expected) = parse_semver(tag) else {
        return true;
    };
    let version = version_line
        .strip_prefix("stateroot ")
        .unwrap_or(version_line);
    parse_semver(version) == Some(expected)
}

/// Replace `current_exe` with `new_binary`, rolling back on any failure.
///
/// Hardening contract (fail closed): the current binary is fingerprinted
/// before anything in its directory is touched; the swap is journaled so a
/// process death mid-swap is visible to `stateroot doctor`; and the journal
/// is cleared only after the installed binary's `--version` readback
/// confirms the target tag.
pub fn self_replace(
    config_dir: &Path,
    current_exe: &Path,
    new_binary: &Path,
    to_version: &str,
) -> anyhow::Result<SelfUpdateOutcome> {
    let current_exe = std::fs::canonicalize(current_exe)
        .with_context(|| format!("resolving {}", current_exe.display()))?;
    let new_binary = std::fs::canonicalize(new_binary)
        .with_context(|| format!("resolving {}", new_binary.display()))?;
    if current_exe == new_binary {
        anyhow::bail!("binary resolves to the current executable itself — nothing to do");
    }
    let dir = current_exe
        .parent()
        .ok_or_else(|| anyhow!("{} has no parent directory", current_exe.display()))?;
    let file_name = current_exe
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| anyhow!("{}: non-UTF8 file name", current_exe.display()))?;
    let stem = current_exe
        .file_stem()
        .and_then(|n| n.to_str())
        .unwrap_or(file_name);

    let old_version = fingerprint_current_exe(&current_exe)?;
    journal_update(
        config_dir,
        old_version.trim_start_matches("stateroot "),
        to_version,
    );

    // Cleanup pass: delete stale `<stem>*.old*` siblings from previous runs.
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.starts_with(stem) && name.contains(".old") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    let parked = park_target(dir, file_name);
    if let Err(err) = rename_retrying(&current_exe, &parked) {
        // The swap never started — a parked-failure journal would falsely
        // read as an interruption to doctor.
        journal_clear(config_dir);
        return Err(err).with_context(|| {
            format!(
                "could not rename {} → {} (is the install directory writable?)",
                current_exe.display(),
                parked.display()
            )
        });
    }

    let outcome =
        install_and_verify(&current_exe, &new_binary, Some(old_version)).and_then(|outcome| {
            if version_confirms_tag(&outcome.new_version, to_version) {
                Ok(outcome)
            } else {
                Err(anyhow!(
                    "installed binary reports `{}`, expected the {to_version} release",
                    outcome.new_version
                ))
            }
        });
    if let Err(err) = outcome {
        let _ = std::fs::remove_file(&current_exe);
        if let Err(rollback_err) = rename_retrying(&parked, &current_exe) {
            // The park could not be restored: the journal stays in_progress —
            // this genuinely IS the interrupted state doctor must surface.
            return Err(anyhow!(
                "self-update failed ({err:#}) AND rollback failed ({rollback_err:#}) — \
                 the previous binary is parked at {}; restore it manually",
                parked.display()
            ));
        }
        journal_mark_rolled_back(config_dir);
        return Err(anyhow!(
            "self-update failed, previous binary restored: {err:#}"
        ));
    }
    let mut outcome = outcome?;
    outcome.installed_path = current_exe;
    let _ = std::fs::remove_file(&parked);
    journal_clear(config_dir);
    Ok(outcome)
}

/// Rename with a bounded retry on ETXTBSY/EBUSY: drvfs (WSL `/mnt/*`)
/// releases executable handles asynchronously, so renaming a just-run binary
/// can transiently fail with os error 26/16. Real product hardening for
/// self-update on WSL — and it deflakes the tests at the source.
fn rename_retrying(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut attempt = 0;
    loop {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(err) if matches!(err.raw_os_error(), Some(16) | Some(26)) && attempt < 5 => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(50 * attempt));
            }
            Err(err) => return Err(err),
        }
    }
}

/// Where to park the old exe: `<file-name>.old`, falling back to a
/// timestamped variant when that name exists and can't be removed.
fn park_target(dir: &Path, file_name: &str) -> PathBuf {
    let plain = dir.join(format!("{file_name}.old"));
    if !plain.exists() || std::fs::remove_file(&plain).is_ok() {
        return plain;
    }
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    dir.join(format!("{file_name}.old-{secs}"))
}

fn install_and_verify(
    installed: &Path,
    new_binary: &Path,
    old_version: Option<String>,
) -> anyhow::Result<SelfUpdateOutcome> {
    {
        let mut source = std::fs::File::open(new_binary)
            .with_context(|| format!("opening {}", new_binary.display()))?;
        let mut target = std::fs::File::create(installed)
            .with_context(|| format!("creating {}", installed.display()))?;
        std::io::copy(&mut source, &mut target)
            .with_context(|| format!("copying into {}", installed.display()))?;
        use std::io::Write as _;
        target.flush()?;
    }
    set_executable_if_unix(installed, new_binary)?;
    let new_version = verify_binary(installed).map_err(|err| {
        anyhow!(
            "installed binary failed verification ({err}) — {}",
            installed.display()
        )
    })?;
    Ok(SelfUpdateOutcome {
        old_version,
        new_version,
        installed_path: installed.to_path_buf(),
    })
}

#[cfg(unix)]
fn set_executable_if_unix(installed: &Path, source: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(source)
        .map(|m| m.permissions().mode())
        // HTTP downloads are materialized as regular files (normally 0644),
        // even though their release asset is an executable. Preserve the
        // source permissions while always making the replacement runnable.
        .unwrap_or(0o755)
        | 0o111;
    std::fs::set_permissions(installed, std::fs::Permissions::from_mode(mode))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_executable_if_unix(_installed: &Path, _source: &Path) -> anyhow::Result<()> {
    Ok(())
}

/// Run `path --version`; Ok(first stdout line) on exit 0.
///
/// Retries ETXTBSY/EBUSY on spawn: drvfs (WSL `/mnt/*`) releases executable
/// handles asynchronously, so executing a just-written binary can transiently
/// fail with os error 26 — without this, a WSL self-update spuriously fails
/// verification and rolls back.
fn verify_binary(path: &Path) -> Result<String, String> {
    let mut attempt = 0;
    let mut cmd = std::process::Command::new(path);
    cmd.arg("--version").stdin(std::process::Stdio::null());
    super::detached::hide_console(&mut cmd);
    let output = loop {
        match cmd.output() {
            Err(err) if matches!(err.raw_os_error(), Some(16) | Some(26)) && attempt < 5 => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(50 * attempt));
            }
            other => break other.map_err(|err| format!("could not execute: {err}"))?,
        }
    };
    if !output.status.success() {
        return Err(format!("`--version` exited with {}", output.status));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(text.lines().next().unwrap_or("").trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheduled_update_gates_on_cache_freshness_and_the_lock() {
        let dir = tempfile::tempdir().expect("dir");
        let worker = Path::new("/bin/true");
        if !worker.is_file() {
            eprintln!("skipping: /bin/true unavailable");
            return;
        }
        let now = chrono::Utc::now().to_rfc3339();
        // Fresh cache → never fires.
        std::fs::write(
            dir.path().join("update-check.json"),
            format!(r#"{{"latest_tag": "v9.9.9", "checked_at": "{now}"}}"#),
        )
        .expect("cache");
        spawn_scheduled_update(dir.path(), 6, worker);
        assert!(
            !dir.path().join("update-in-progress").exists(),
            "fresh cache"
        );
        // Stale cache → fires once, writes the lock.
        std::fs::write(
            dir.path().join("update-check.json"),
            r#"{"latest_tag": "v9.9.9", "checked_at": "2020-01-01T00:00:00Z"}"#,
        )
        .expect("cache");
        spawn_scheduled_update(dir.path(), 6, worker);
        assert!(
            dir.path().join("update-in-progress").exists(),
            "stale fires"
        );
        // Live lock → no second fire (lock content unchanged).
        let before = std::fs::read_to_string(dir.path().join("update-in-progress")).expect("lock");
        spawn_scheduled_update(dir.path(), 6, worker);
        let after = std::fs::read_to_string(dir.path().join("update-in-progress")).expect("lock");
        assert_eq!(before, after, "live lock blocks respawn");
    }

    #[test]
    fn update_notice_reads_the_cache_and_stays_honest() {
        let dir = tempfile::tempdir().expect("dir");
        assert!(update_notice(dir.path()).is_none(), "no cache file");
        std::fs::write(
            dir.path().join("update-check.json"),
            r#"{"latest_tag": "v999.0.0", "checked_at": "2026-08-25T00:00:00Z"}"#,
        )
        .expect("cache");
        let notice = update_notice(dir.path()).expect("notice");
        assert!(notice.contains("v999.0.0"), "{notice}");
        assert!(notice.contains("self-update"), "{notice}");
        // Same version as this binary → no nudge.
        std::fs::write(
            dir.path().join("update-check.json"),
            format!(
                r#"{{"latest_tag": "v{}", "checked_at": "2026-08-25T00:00:00Z"}}"#,
                crate::cli::BUILD_VERSION
            ),
        )
        .expect("cache");
        assert!(
            update_notice(dir.path()).is_none(),
            "same version, no nudge"
        );
    }

    fn stub_binary(dir: &Path, name: &str) -> Option<PathBuf> {
        let source = Path::new("/bin/true");
        if !source.is_file() {
            return None;
        }
        let path = dir.join(name);
        std::fs::copy(source, &path).expect("stub");
        Some(path)
    }

    /// Executable stub answering `--version` with a `stateroot <version>`
    /// line — the fingerprint gate refuses anything less.
    #[cfg(unix)]
    fn stateroot_stub(dir: &Path, name: &str, version: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\necho 'stateroot {version}'\n")).expect("stub");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        path
    }

    #[test]
    fn cloud_owned_executable_refusal_requires_marker_and_recorded_exe() {
        let dir = tempfile::tempdir().expect("tmp");
        let target = dir.path().join("installed-stateroot");
        std::fs::write(&target, b"fixture").expect("target");
        assert!(
            cloud_owned_executable_refusal(dir.path(), &target).is_none(),
            "no marker: ordinary standalone binary"
        );
        let registration = |version: &str, exe: &Path| {
            serde_json::json!({
                "schema_version": "stateroot.continuity-registration.v1",
                "kind": "detached",
                "installed_at": "2026-01-01T00:00:00Z",
                "exe": exe.display().to_string(),
                "config_home": dir.path().display().to_string(),
                "build_version": version,
            })
        };
        let registration_path = stateroot_core::continuity::service_registration_path(dir.path());
        std::fs::write(
            &registration_path,
            serde_json::to_vec(&registration("0.1.10-dev.25+cloud", &target)).unwrap(),
        )
        .expect("cloud registration");
        let refusal = cloud_owned_executable_refusal(dir.path(), &target).expect("refusal");
        assert!(refusal.contains("Cloud-owned (+cloud marker)"), "{refusal}");
        assert!(refusal.contains("service install"), "{refusal}");
        let other = dir.path().join("other-stateroot");
        std::fs::write(&other, b"other").expect("other");
        assert!(
            cloud_owned_executable_refusal(dir.path(), &other).is_none(),
            "standalone binary at a different path may still update its own bytes"
        );
        std::fs::write(
            &registration_path,
            serde_json::to_vec(&registration("0.1.10-dev.25", &target)).unwrap(),
        )
        .expect("standalone registration");
        assert!(
            cloud_owned_executable_refusal(dir.path(), &target).is_none(),
            "standalone-owned service executable is a normal upgrade target"
        );
        std::fs::write(
            stateroot_core::continuity::service_heartbeat_path(dir.path()),
            serde_json::to_vec(&serde_json::json!({
                "schema_version": "stateroot.continuity-heartbeat.v1",
                "pid": u32::MAX - 1,
                "beat_at": "2020-01-01T00:00:00Z",
                "version": "0.1.10-dev.25+cloud",
                "exe": target.display().to_string(),
                "config_home": dir.path().display().to_string(),
            }))
            .unwrap(),
        )
        .expect("offline cloud heartbeat");
        assert!(
            cloud_owned_executable_refusal(dir.path(), &target).is_some(),
            "heartbeat.version marker protects the recorded executable even offline"
        );
        std::fs::remove_file(stateroot_core::continuity::service_heartbeat_path(
            dir.path(),
        ))
        .expect("clear heartbeat");
        std::fs::write(
            &registration_path,
            serde_json::to_vec(&registration("0.3.0-dev.366", &target)).unwrap(),
        )
        .expect("overwritten standalone registration");
        stateroot_core::continuity::write_continuity_owner(
            dir.path(),
            &stateroot_core::continuity::new_owner_record(
                dir.path(),
                stateroot_core::continuity::OWNER_CLOUD,
                stateroot_core::continuity::DESIRED_RUNNING,
                &target,
            ),
        )
        .expect("durable cloud owner");
        let durable = cloud_owned_executable_refusal(dir.path(), &target).expect("durable refusal");
        assert!(durable.contains("durable owner record"), "{durable}");
    }

    #[cfg(unix)]
    #[test]
    fn rearm_install_skips_cloud_owned_service_but_runs_for_standalone() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tmp");
        let marker = dir.path().join("rearm-ran");
        let stub = dir.path().join("installed-stateroot");
        std::fs::write(
            &stub,
            format!("#!/bin/sh\nprintf ran > '{}'\n", marker.display()),
        )
        .expect("stub");
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755))
            .expect("chmod stub");
        let registration_path = stateroot_core::continuity::service_registration_path(dir.path());
        std::fs::write(
            &registration_path,
            serde_json::to_vec(&serde_json::json!({
                "schema_version": "stateroot.continuity-registration.v1",
                "kind": "detached",
                "installed_at": "2026-01-01T00:00:00Z",
                "exe": "/cloud/bin/stateroot",
                "config_home": dir.path().display().to_string(),
                "build_version": "0.1.10-dev.25+cloud",
            }))
            .unwrap(),
        )
        .expect("cloud registration");
        rearm_install(dir.path(), &stub, true);
        assert!(
            !marker.exists(),
            "Cloud-owned service must not trigger standalone install/rearm"
        );
        std::fs::remove_file(&registration_path).expect("remove cloud registration");
        rearm_install(dir.path(), &stub, true);
        assert!(
            marker.exists(),
            "normal standalone update still re-arms install"
        );
    }

    #[cfg(unix)]
    #[test]
    fn self_replace_happy_path_replaces_and_cleans_stale() {
        let dir = tempfile::tempdir().expect("tmp");
        let installed = stateroot_stub(dir.path(), "stateroot.exe", "0.1.0");
        let stale = dir.path().join("stateroot.exe.old-prev");
        std::fs::write(&stale, b"stale").expect("stale");
        let new_binary = stateroot_stub(dir.path(), "new-stateroot.exe", "0.2.0");
        let outcome =
            self_replace(dir.path(), &installed, &new_binary, "v0.2.0").expect("self_replace");
        assert_eq!(
            std::fs::read(&installed).expect("installed"),
            std::fs::read(&new_binary).expect("source")
        );
        assert_eq!(outcome.old_version.as_deref(), Some("stateroot 0.1.0"));
        assert_eq!(outcome.new_version, "stateroot 0.2.0");
        assert!(!dir.path().join("stateroot.exe.old").exists());
        assert!(!stale.exists());
    }

    #[cfg(unix)]
    #[test]
    fn self_replace_makes_a_downloaded_non_executable_asset_runnable() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tmp");
        let installed = stateroot_stub(dir.path(), "stateroot", "0.1.0");
        let new_binary = stateroot_stub(dir.path(), "update-download", "0.2.0");
        std::fs::set_permissions(&new_binary, std::fs::Permissions::from_mode(0o644))
            .expect("make download non-executable");

        self_replace(dir.path(), &installed, &new_binary, "v0.2.0").expect("self_replace");

        let mode = std::fs::metadata(&installed)
            .expect("installed metadata")
            .permissions()
            .mode();
        assert_ne!(mode & 0o111, 0, "installed binary must be executable");
        verify_binary(&installed).expect("installed binary must run");
    }

    #[cfg(unix)]
    #[test]
    fn self_replace_bogus_binary_rolls_back() {
        let dir = tempfile::tempdir().expect("tmp");
        let installed = stateroot_stub(dir.path(), "stateroot.exe", "0.1.0");
        let bogus = dir.path().join("bogus.exe");
        std::fs::write(&bogus, b"definitely not an executable").expect("bogus");
        let err = self_replace(dir.path(), &installed, &bogus, "v0.2.0").expect_err("must fail");
        assert!(format!("{err:#}").contains("previous binary restored"));
        let restored = std::fs::read_to_string(&installed).expect("installed");
        assert!(restored.contains("stateroot 0.1.0"), "{restored}");
        assert!(!dir.path().join("stateroot.exe.old").exists());
    }

    #[test]
    fn self_replace_same_path_refusal() {
        let dir = tempfile::tempdir().expect("tmp");
        let installed = dir.path().join("stateroot.exe");
        std::fs::write(&installed, b"OLD-CONTENT").expect("old exe");
        let err =
            self_replace(dir.path(), &installed, &installed, "v9.9.9").expect_err("must refuse");
        assert!(format!("{err:#}").contains("current executable itself"));
        assert_eq!(
            std::fs::read(&installed).expect("installed"),
            b"OLD-CONTENT"
        );
        assert!(
            !update_journal_path(dir.path()).exists(),
            "refusal leaves no journal behind"
        );
    }

    #[test]
    fn self_replace_refuses_a_binary_that_cannot_answer() {
        let dir = tempfile::tempdir().expect("tmp");
        let installed = dir.path().join("stateroot.exe");
        std::fs::write(&installed, b"OLD-CONTENT").expect("old exe");
        let new_binary = dir.path().join("new.exe");
        std::fs::write(&new_binary, b"NEW-CONTENT").expect("new");
        let err =
            self_replace(dir.path(), &installed, &new_binary, "v9.9.9").expect_err("must refuse");
        assert!(
            format!("{err:#}").contains("refusing to replace"),
            "{err:#}"
        );
        assert_eq!(
            std::fs::read(&installed).expect("installed"),
            b"OLD-CONTENT",
            "an unverified actor is left completely untouched"
        );
        assert!(!update_journal_path(dir.path()).exists());
        assert!(!dir.path().join("stateroot.exe.old").exists());
    }

    #[test]
    fn self_replace_refuses_a_foreign_binary() {
        let dir = tempfile::tempdir().expect("tmp");
        // /bin/true answers `--version` (where it does) without a
        // `stateroot ` prefix — a renamed foreign tool must never be parked.
        let Some(foreign) = stub_binary(dir.path(), "stateroot.exe") else {
            eprintln!("skipping: /bin/true unavailable");
            return;
        };
        let Some(new_binary) = stub_binary(dir.path(), "new.exe") else {
            eprintln!("skipping: /bin/true unavailable");
            return;
        };
        let err =
            self_replace(dir.path(), &foreign, &new_binary, "v9.9.9").expect_err("must refuse");
        assert!(
            format!("{err:#}").contains("refusing to replace"),
            "{err:#}"
        );
        assert!(!update_journal_path(dir.path()).exists());
        assert!(!dir.path().join("stateroot.exe.old").exists());
    }

    #[cfg(unix)]
    #[test]
    fn self_replace_writes_then_clears_the_journal_on_success() {
        let dir = tempfile::tempdir().expect("tmp");
        let installed = stateroot_stub(dir.path(), "stateroot", "0.1.0");
        let new_binary = stateroot_stub(dir.path(), "update-download", "0.2.0");
        self_replace(dir.path(), &installed, &new_binary, "v0.2.0").expect("self_replace");
        assert!(
            !update_journal_path(dir.path()).exists(),
            "journal cleared once the new binary confirms the target version"
        );
    }

    #[cfg(unix)]
    #[test]
    fn self_replace_marks_the_journal_rolled_back_when_the_new_binary_lies() {
        let dir = tempfile::tempdir().expect("tmp");
        let installed = stateroot_stub(dir.path(), "stateroot", "0.1.0");
        let wrong = stateroot_stub(dir.path(), "update-download", "9.9.9");
        let err = self_replace(dir.path(), &installed, &wrong, "v0.2.0")
            .expect_err("version mismatch must roll back");
        assert!(
            format!("{err:#}").contains("previous binary restored"),
            "{err:#}"
        );
        let restored = std::fs::read_to_string(&installed).expect("restored");
        assert!(restored.contains("stateroot 0.1.0"), "{restored}");
        // Honest record: rolled back, not interrupted — the process finished.
        let text = std::fs::read_to_string(update_journal_path(dir.path())).expect("journal kept");
        let journal: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(journal["status"], "rolled_back");
        assert_eq!(journal["from_version"], "0.1.0");
        assert_eq!(journal["to_version"], "v0.2.0");
        assert!(journal["started_at"].as_str().is_some());
        assert!(journal["finished_at"].as_str().is_some());
    }

    #[test]
    fn version_confirmation_matches_semver_tags_and_passes_nightly() {
        assert!(version_confirms_tag("stateroot 0.2.0", "v0.2.0"));
        assert!(version_confirms_tag("stateroot 0.2.0", "0.2.0"));
        assert!(!version_confirms_tag("stateroot 0.1.9", "v0.2.0"));
        assert!(!version_confirms_tag("stateroot 0.1.10-dev.125", "v0.2.0"));
        assert!(version_confirms_tag("stateroot 0.1.10-dev.125", "nightly"));
    }

    fn test_ctx(dir: &Path) -> crate::commands::Ctx {
        crate::commands::Ctx {
            cwd: dir.to_path_buf(),
            config_dir: dir.to_path_buf(),
            config: stateroot_core::config::AppConfig::default(),
        }
    }

    fn test_ctx_with_repo(dir: &Path, repo: &str) -> crate::commands::Ctx {
        let mut ctx = test_ctx(dir);
        ctx.config.update.repo = repo.to_string();
        ctx
    }

    /// SAFETY for every set/remove below: serialized by the shared test env lock.
    fn set_env(key: &str, value: Option<&str>) -> Option<String> {
        let prior = std::env::var(key).ok();
        unsafe {
            match value {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
        prior
    }

    /// Process-env guard for token-resolution tests: clears GH_TOKEN /
    /// GITHUB_TOKEN and points STATEROOT_TEST_HOME at an empty temp home
    /// (so the real ~/.config/gh/hosts.yml is never read). Restores
    /// everything on drop.
    struct TokenEnv {
        priors: Vec<(&'static str, Option<String>)>,
        _guard: std::sync::MutexGuard<'static, ()>,
    }

    fn clean_token_env() -> (TokenEnv, tempfile::TempDir) {
        let guard = crate::test_env::env_lock();
        let home = tempfile::tempdir().expect("home");
        let home_str = home.path().to_string_lossy().into_owned();
        let priors = vec![
            ("GH_TOKEN", set_env("GH_TOKEN", None)),
            ("GITHUB_TOKEN", set_env("GITHUB_TOKEN", None)),
            (
                "STATEROOT_TEST_HOME",
                set_env("STATEROOT_TEST_HOME", Some(&home_str)),
            ),
            // Captured, not overridden — each test points it at its mock.
            (
                "STATEROOT_GITHUB_API_BASE",
                std::env::var("STATEROOT_GITHUB_API_BASE").ok(),
            ),
        ];
        (
            TokenEnv {
                priors,
                _guard: guard,
            },
            home,
        )
    }

    impl Drop for TokenEnv {
        fn drop(&mut self) {
            for (key, prior) in self.priors.drain(..) {
                let _ = set_env(key, prior.as_deref());
            }
        }
    }

    /// Release payload carrying BOTH the API asset url and the browser url —
    /// the updater must prefer the API one (works with octet-stream + auth).
    fn release_json(server: &wiremock::MockServer, tag: &str) -> Value {
        json!({
            "tag_name": tag,
            "assets": [
                {
                    "name": asset_name(),
                    "url": format!("{}/api-asset", server.uri()),
                    "browser_download_url": format!("{}/browser-asset", server.uri()),
                },
                {
                    "name": "checksums.txt",
                    "url": format!("{}/api-checksums", server.uri()),
                    "browser_download_url": format!("{}/browser-checksums", server.uri()),
                }
            ]
        })
    }

    #[tokio::test]
    async fn checksum_mismatch_keeps_old_binary() {
        let (_env, _home) = clean_token_env();
        let server = wiremock::MockServer::start().await;
        let asset_bytes = b"new binary content";
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/asset"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(asset_bytes.to_vec()))
            .expect(1)
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/checksums.txt"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_string(format!(
                    "0000000000000000000000000000000000000000000000000000000000000000  {}
",
                    asset_name()
                )),
            )
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tmp");
        let ctx = test_ctx(dir.path());
        let err = download_verified(
            &ctx,
            &format!("{}/asset", server.uri()),
            &format!("{}/checksums.txt", server.uri()),
        )
        .await
        .expect_err("checksum mismatch must fail");
        assert!(format!("{err:#}").contains("checksum mismatch"), "{err:#}");
        assert!(
            !dir.path()
                .join(format!("update-download-{}", std::process::id()))
                .exists(),
            "no partial download left behind"
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn correct_checksum_passes_verification() {
        let (_env, _home) = clean_token_env();
        use sha2::Digest as _;
        let asset_bytes = b"verified binary payload";
        let sha = format!("{:x}", sha2::Sha256::digest(asset_bytes));
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/asset"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(asset_bytes.to_vec()))
            .expect(1)
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/checksums.txt"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_string(format!(
                    "{sha}  {}
",
                    asset_name()
                )),
            )
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tmp");
        let ctx = test_ctx(dir.path());
        let path = download_verified(
            &ctx,
            &format!("{}/asset", server.uri()),
            &format!("{}/checksums.txt", server.uri()),
        )
        .await
        .expect("verified download");
        assert_eq!(std::fs::read(&path).expect("tmp"), asset_bytes);
        server.verify().await;
    }

    #[tokio::test]
    async fn cargo_artifact_refusal_precedes_any_download() {
        // The install-eligibility gate fires before the network: no asset or
        // checksum request is made and no download temp file is created.
        let (_env, _home) = clean_token_env();
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .respond_with(wiremock::ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tmp");
        let ctx = test_ctx(dir.path());
        let exe = std::env::current_exe().expect("current exe");
        assert!(
            is_cargo_build_artifact(&exe),
            "the unit-test binary is itself a cargo build artifact"
        );
        let info = ReleaseInfo {
            tag: "v9.9.9".into(),
            name: String::new(),
            asset_url: format!("{}/asset", server.uri()),
            checksums_url: format!("{}/checksums.txt", server.uri()),
            extension_manifest_url: None,
            extension_vsix_url: None,
            extension_vsix_name: None,
        };
        let installed = download_and_install_quiet(&ctx, &info, true)
            .await
            .expect("the refusal is a documented Ok result, not an error");
        assert_eq!(installed, exe);
        assert!(
            !dir.path()
                .join(format!("update-download-{}", std::process::id()))
                .exists(),
            "no download temp file created"
        );
        server.verify().await;
    }

    #[test]
    fn token_env_precedence_and_trim() {
        let (_env, _home) = clean_token_env();
        let _ = set_env("GH_TOKEN", Some("  gh-tok  "));
        let _ = set_env("GITHUB_TOKEN", Some("github-tok"));
        assert_eq!(token_from_env().as_deref(), Some("gh-tok"));
        let _ = set_env("GH_TOKEN", None);
        assert_eq!(token_from_env().as_deref(), Some("github-tok"));
    }

    #[test]
    fn store_token_parses_nested_and_flat() {
        assert_eq!(
            parse_store_token(r#"{"github":{"oauth_token":"nested-tok"}}"#).as_deref(),
            Some("nested-tok")
        );
        assert_eq!(
            parse_store_token(r#"{"github_token":"flat-tok"}"#).as_deref(),
            Some("flat-tok")
        );
        assert_eq!(parse_store_token("not json"), None);
        assert_eq!(parse_store_token(r#"{"github":{}}"#), None);
    }

    #[test]
    fn gh_hosts_token_parses_leniently() {
        let text = "github.com:\n    oauth_token: gho_abc123\n    user: octo\n";
        assert_eq!(parse_gh_hosts_token(text).as_deref(), Some("gho_abc123"));
        let quoted = "github.com:\n  oauth_token: \"quoted-tok\"\n";
        assert_eq!(parse_gh_hosts_token(quoted).as_deref(), Some("quoted-tok"));
        assert_eq!(parse_gh_hosts_token("github.com:\n  user: octo\n"), None);
    }

    #[test]
    fn checksum_for_matches_filename_not_substring() {
        let text = "aaa  stateroot-linux-x64\nbbb  stateroot-vscode-0.2.19.vsix\nccc *stateroot-extension.json\n";
        assert_eq!(
            checksum_for(text, "stateroot-vscode-0.2.19.vsix").as_deref(),
            Some("bbb")
        );
        assert_eq!(
            checksum_for(text, "stateroot-extension.json").as_deref(),
            Some("ccc")
        );
        assert_eq!(checksum_for(text, "stateroot"), None);
    }

    #[tokio::test]
    async fn release_lookup_attaches_env_token() {
        let (_env, _home) = clean_token_env();
        let _ = set_env("GH_TOKEN", Some("env-tok"));
        let server = wiremock::MockServer::start().await;
        let _ = set_env("STATEROOT_GITHUB_API_BASE", Some(&server.uri()));
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/repos/o/r/releases/tags/nightly"))
            .and(wiremock::matchers::header(
                "Authorization",
                "Bearer env-tok",
            ))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_json(release_json(&server, "nightly")),
            )
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tmp");
        let ctx = test_ctx_with_repo(dir.path(), "o/r");
        let info = fetch_tagged_release(&ctx, "nightly")
            .await
            .expect("release");
        assert_eq!(info.tag, "nightly");
        // API asset URL preferred over browser_download_url.
        assert!(info.asset_url.ends_with("/api-asset"), "{}", info.asset_url);
        assert!(
            info.checksums_url.ends_with("/api-checksums"),
            "{}",
            info.checksums_url
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn release_lookup_attaches_store_token() {
        let (_env, _home) = clean_token_env();
        let dir = tempfile::tempdir().expect("tmp");
        std::fs::write(
            dir.path().join("credentials.json"),
            r#"{"github":{"oauth_token":"store-tok"}}"#,
        )
        .expect("credentials");
        let server = wiremock::MockServer::start().await;
        let _ = set_env("STATEROOT_GITHUB_API_BASE", Some(&server.uri()));
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/repos/o/r/releases/tags/nightly"))
            .and(wiremock::matchers::header(
                "Authorization",
                "Bearer store-tok",
            ))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_json(release_json(&server, "nightly")),
            )
            .expect(1)
            .mount(&server)
            .await;
        let ctx = test_ctx_with_repo(dir.path(), "o/r");
        fetch_tagged_release(&ctx, "nightly")
            .await
            .expect("release");
        server.verify().await;
    }

    #[tokio::test]
    async fn release_lookup_attaches_gh_hosts_token() {
        let (_env, home) = clean_token_env();
        let gh_dir = home.path().join(".config/gh");
        std::fs::create_dir_all(&gh_dir).expect("gh dir");
        std::fs::write(
            gh_dir.join("hosts.yml"),
            "github.com:\n  oauth_token: gho_ghcli\n  user: octo\n",
        )
        .expect("hosts.yml");
        let server = wiremock::MockServer::start().await;
        let _ = set_env("STATEROOT_GITHUB_API_BASE", Some(&server.uri()));
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/repos/o/r/releases/tags/nightly"))
            .and(wiremock::matchers::header(
                "Authorization",
                "Bearer gho_ghcli",
            ))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_json(release_json(&server, "nightly")),
            )
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tmp");
        let ctx = test_ctx_with_repo(dir.path(), "o/r");
        fetch_tagged_release(&ctx, "nightly")
            .await
            .expect("release");
        server.verify().await;
    }

    #[tokio::test]
    async fn rate_limit_fallback_preserves_identity_and_checksum_verification() {
        use sha2::Digest as _;
        let (_env, _home) = clean_token_env();
        for (status, tag, token, corrupt) in [
            (403, Some("nightly"), None, false),
            (429, None, None, true),
            (403, Some("v0.2.10"), Some("limited-token"), false),
        ] {
            let _ = set_env("GH_TOKEN", token);
            let server = wiremock::MockServer::start().await;
            let _ = set_env("STATEROOT_GITHUB_API_BASE", Some(&server.uri()));
            let label = tag.unwrap_or("v0.2.10");
            wiremock::Mock::given(wiremock::matchers::path(
                reqwest::Url::parse(&release_api_url("o/r", tag))
                    .unwrap()
                    .path(),
            ))
            .respond_with(
                wiremock::ResponseTemplate::new(status).insert_header("x-ratelimit-remaining", "0"),
            )
            .expect(1)
            .mount(&server)
            .await;
            let mut body = release_json(&server, label);
            let name = if label == "nightly" {
                "StateRoot 0.2.10-dev.300 (rolling preview)"
            } else {
                "StateRoot v0.2.10"
            };
            body["name"] = json!(name);
            let release = tag
                .map(|v| format!("download/{v}"))
                .unwrap_or_else(|| "latest/download".into());
            let public_path = format!("/o/r/releases/{release}/stateroot-release.json");
            wiremock::Mock::given(wiremock::matchers::path(public_path.clone()))
                .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(body))
                .expect(1)
                .mount(&server)
                .await;
            wiremock::Mock::given(wiremock::matchers::path("/browser-asset"))
                .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(b"binary"))
                .expect(1)
                .mount(&server)
                .await;
            let checksum = if corrupt {
                "0".repeat(64)
            } else {
                format!("{:x}", sha2::Sha256::digest(b"binary"))
            };
            wiremock::Mock::given(wiremock::matchers::path("/browser-checksums"))
                .respond_with(
                    wiremock::ResponseTemplate::new(200)
                        .set_body_string(format!("{checksum}  {}\n", asset_name())),
                )
                .expect(1)
                .mount(&server)
                .await;
            let dir = tempfile::tempdir().unwrap();
            let ctx = test_ctx_with_repo(dir.path(), "o/r");
            let info = fetch_release(&ctx, tag).await.expect("public fallback");
            assert_eq!(info.tag, label);
            assert_eq!(info.name, name);
            assert!(info.asset_url.ends_with("/browser-asset"));
            let dest = dir.path().join("installed");
            std::fs::write(&dest, b"old").unwrap();
            let result = download_verified_asset(
                &ctx,
                &info.asset_url,
                &info.checksums_url,
                asset_name(),
                &dest,
            )
            .await;
            if corrupt {
                assert!(result
                    .unwrap_err()
                    .to_string()
                    .contains("checksum mismatch"));
                assert_eq!(std::fs::read(&dest).unwrap(), b"old");
            } else {
                result.unwrap();
                assert_eq!(std::fs::read(&dest).unwrap(), b"binary");
            }
            let requests = server.received_requests().await.unwrap();
            let public = requests
                .iter()
                .find(|r| r.url.path() == public_path)
                .unwrap();
            assert!(!public.headers.contains_key("authorization"));
            assert_eq!(
                requests.len(),
                4,
                "one API request, one fallback, two verified downloads"
            );
            server.verify().await;
        }
    }

    #[tokio::test]
    async fn unavailable_public_metadata_reports_limit_and_reset_without_guessing() {
        let (_env, _home) = clean_token_env();
        let server = wiremock::MockServer::start().await;
        let _ = set_env("STATEROOT_GITHUB_API_BASE", Some(&server.uri()));
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/repos/o/r/releases/tags/nightly"))
            .respond_with(
                wiremock::ResponseTemplate::new(403)
                    .insert_header("x-ratelimit-reset", "1900000000")
                    .set_body_string("{\"message\":\"API rate limit exceeded for 203.0.113.7.\"}"),
            )
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tmp");
        let ctx = test_ctx_with_repo(dir.path(), "o/r");
        let err = fetch_tagged_release(&ctx, "nightly")
            .await
            .expect_err("403 must fail");
        let msg = format!("{err:#}");
        assert!(msg.contains("rate limit"), "{msg}");
        assert!(msg.contains("GH_TOKEN"), "{msg}");
        assert!(msg.contains("1900000000"), "{msg}");
        assert!(msg.contains("public release metadata unavailable"), "{msg}");
        assert!(!msg.contains("private"), "{msg}");
        server.verify().await;
    }

    #[tokio::test]
    async fn public_metadata_rejects_wrong_tag_and_missing_nightly_identity() {
        let (_env, _home) = clean_token_env();
        for (tag, name, reason) in [
            ("v0.2.10", "StateRoot 0.2.10", "does not match"),
            ("nightly", "", "no comparable build version"),
        ] {
            let server = wiremock::MockServer::start().await;
            let _ = set_env("STATEROOT_GITHUB_API_BASE", Some(&server.uri()));
            let mut body = release_json(&server, tag);
            body["name"] = json!(name);
            wiremock::Mock::given(wiremock::matchers::path(
                "/o/r/releases/download/nightly/stateroot-release.json",
            ))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(body))
            .expect(1)
            .mount(&server)
            .await;
            let error = fetch_public_release(&reqwest::Client::new(), "o/r", Some("nightly"))
                .await
                .unwrap_err();
            assert!(error.to_string().contains(reason), "{error}");
        }
    }

    #[tokio::test]
    async fn forbidden_without_rate_evidence_surfaces_real_status_and_body() {
        let (_env, _home) = clean_token_env();
        for token in [None, Some("env-tok")] {
            let _ = set_env("GH_TOKEN", token);
            let server = wiremock::MockServer::start().await;
            let _ = set_env("STATEROOT_GITHUB_API_BASE", Some(&server.uri()));
            wiremock::Mock::given(wiremock::matchers::method("GET"))
                .and(wiremock::matchers::path("/repos/o/r/releases/tags/nightly"))
                .respond_with(wiremock::ResponseTemplate::new(403).set_body_string(
                    "{\"message\":\"You have triggered an abuse detection mechanism.\"}",
                ))
                .expect(1)
                .mount(&server)
                .await;
            let dir = tempfile::tempdir().expect("tmp");
            let ctx = test_ctx_with_repo(dir.path(), "o/r");
            let err = fetch_tagged_release(&ctx, "nightly")
                .await
                .expect_err("403 must fail");
            let msg = format!("{err:#}");
            assert!(msg.contains("HTTP 403"), "{msg}");
            assert!(msg.contains("abuse detection"), "{msg}");
            assert!(!msg.contains("rate limit"), "{msg}");
            assert_eq!(server.received_requests().await.unwrap().len(), 1);
            server.verify().await;
        }
    }

    #[test]
    fn public_assets_avoid_api_quota_but_authenticated_assets_keep_api_support() {
        let body = json!({"tag_name":"v0.2.10", "assets":[
            {"name":asset_name(), "url":"https://api.github.com/asset", "browser_download_url":"https://github.com/asset"},
            {"name":"checksums.txt", "url":"https://api.github.com/checksums", "browser_download_url":"https://github.com/checksums"}
        ]});
        assert_eq!(
            assets_from_body(&body, false).unwrap().asset_url,
            "https://github.com/asset"
        );
        assert_eq!(
            assets_from_body(&body, true).unwrap().asset_url,
            "https://api.github.com/asset"
        );
    }

    #[tokio::test]
    async fn asset_download_attaches_token_and_octet_stream() {
        use sha2::Digest as _;
        let (_env, _home) = clean_token_env();
        let _ = set_env("GH_TOKEN", Some("dl-tok"));
        let asset_bytes = b"download with auth";
        let sha = format!("{:x}", sha2::Sha256::digest(asset_bytes));
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/asset"))
            .and(wiremock::matchers::header("Authorization", "Bearer dl-tok"))
            .and(wiremock::matchers::header(
                "Accept",
                "application/octet-stream",
            ))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(asset_bytes.to_vec()))
            .expect(1)
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/checksums.txt"))
            .and(wiremock::matchers::header("Authorization", "Bearer dl-tok"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_string(format!(
                    "{sha}  {}
",
                    asset_name()
                )),
            )
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tmp");
        let ctx = test_ctx(dir.path());
        let path = download_verified(
            &ctx,
            &format!("{}/asset", server.uri()),
            &format!("{}/checksums.txt", server.uri()),
        )
        .await
        .expect("verified download");
        assert_eq!(std::fs::read(&path).expect("tmp"), asset_bytes);
        server.verify().await;
    }

    #[tokio::test]
    async fn public_download_without_token_still_works() {
        // Every token source cleared — the public path needs no auth and
        // must behave exactly as before.
        use sha2::Digest as _;
        let (_env, _home) = clean_token_env();
        let asset_bytes = b"public payload";
        let sha = format!("{:x}", sha2::Sha256::digest(asset_bytes));
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/asset"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(asset_bytes.to_vec()))
            .expect(1)
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/checksums.txt"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_string(format!(
                    "{sha}  {}
",
                    asset_name()
                )),
            )
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tmp");
        let ctx = test_ctx(dir.path());
        let path = download_verified(
            &ctx,
            &format!("{}/asset", server.uri()),
            &format!("{}/checksums.txt", server.uri()),
        )
        .await
        .expect("verified download");
        assert_eq!(std::fs::read(&path).expect("tmp"), asset_bytes);
        server.verify().await;
    }

    #[test]
    fn semver_parse_and_compare() {
        assert_eq!(parse_semver("v0.2.0"), Some((0, 2, 0)));
        assert_eq!(parse_semver("1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_semver("nightly"), None);
        assert!(is_newer(&format!(
            "v{}.{}.{}",
            env!("CARGO_PKG_VERSION_MAJOR"),
            env!("CARGO_PKG_VERSION_MINOR"),
            99
        )));
        assert!(!is_newer("v0.0.1"));
    }

    #[test]
    fn normalize_release_tag_maps_channels() {
        assert_eq!(normalize_release_tag("nightly"), "nightly");
        assert_eq!(normalize_release_tag("Nightly"), "nightly");
        assert_eq!(normalize_release_tag("v0.1.2"), "v0.1.2");
        assert_eq!(normalize_release_tag("0.1.2"), "v0.1.2");
        assert_eq!(normalize_release_tag("  v1.0.0  "), "v1.0.0");
        assert!(is_rolling_preview_tag("nightly"));
        assert!(!is_rolling_preview_tag("v0.1.2"));
    }

    #[test]
    fn parse_dev_version_reads_binary_and_release_name_forms() {
        assert_eq!(parse_dev_version("0.1.9-dev.122"), Some(((0, 1, 9), 122)));
        assert_eq!(
            parse_dev_version("stateroot 0.1.9-dev.122"),
            Some(((0, 1, 9), 122))
        );
        assert_eq!(
            parse_dev_version("StateRoot 0.1.10-dev.125 (rolling preview)"),
            Some(((0, 1, 10), 125))
        );
        assert_eq!(parse_dev_version("v0.1.10"), None);
        assert_eq!(parse_dev_version("nightly"), None);
    }

    #[test]
    fn updater_never_touches_cargo_build_artifacts() {
        assert!(is_cargo_build_artifact(Path::new(
            "/home/dev/stateroot/target/debug/stateroot"
        )));
        // Forward-slash Windows form: Path components split on '/' on every
        // host (backslashes are data on unix).
        assert!(is_cargo_build_artifact(Path::new(
            "C:/dev/stateroot/target/release/stateroot.exe"
        )));
        assert!(!is_cargo_build_artifact(Path::new(
            "/home/dev/.local/bin/stateroot"
        )));
        // CARGO_TARGET_DIR need not contain a directory named `target`.
        let external = tempfile::tempdir().unwrap();
        let profile = external.path().join("external-cache").join("debug");
        std::fs::create_dir_all(profile.join(".fingerprint")).unwrap();
        std::fs::create_dir_all(profile.join("deps")).unwrap();
        assert!(is_cargo_build_artifact(&profile.join("stateroot")));
        assert!(is_cargo_build_artifact(
            &profile.join("deps").join("stateroot-test")
        ));
        assert!(!is_cargo_build_artifact(
            &external.path().join("installed").join("stateroot")
        ));
    }

    #[test]
    fn is_newer_than_never_downgrades_dev_but_offers_newer_production() {
        // A dev build is ahead of its base release: no downgrade path.
        assert!(!is_newer_than("0.1.9-dev.122", "v0.1.9"));
        // …but a genuinely newer production release is offered.
        assert!(is_newer_than("0.1.9-dev.122", "v0.1.10"));
        assert!(is_newer_than("stateroot 0.1.9-dev.122", "v0.1.10"));
        // Production current behaves exactly as before.
        assert!(is_newer_than("0.1.9", "v0.1.10"));
        assert!(!is_newer_than("0.1.10", "v0.1.10"));
        assert!(!is_newer_than("0.1.10", "v0.1.9"));
    }

    #[test]
    fn dev_update_order_compares_base_then_counter() {
        use std::cmp::Ordering;
        // Newer base wins regardless of counter.
        assert_eq!(
            dev_update_order(
                "0.1.9-dev.122",
                "StateRoot 0.1.10-dev.125 (rolling preview)"
            ),
            Some(Ordering::Less)
        );
        // Same base: higher counter is newer.
        assert_eq!(
            dev_update_order(
                "0.1.10-dev.125",
                "StateRoot 0.1.10-dev.130 (rolling preview)"
            ),
            Some(Ordering::Less)
        );
        // Local source builds with a higher counter are never clobbered.
        assert_eq!(
            dev_update_order(
                "0.1.10-dev.999",
                "StateRoot 0.1.10-dev.125 (rolling preview)"
            ),
            Some(Ordering::Greater)
        );
        assert_eq!(
            dev_update_order(
                "0.1.10-dev.125",
                "StateRoot 0.1.10-dev.125 (rolling preview)"
            ),
            Some(Ordering::Equal)
        );
        // Unparseable sides stay honest: None, not a guess.
        assert_eq!(dev_update_order("0.1.10", "StateRoot nightly"), None);
        assert_eq!(dev_update_order("0.1.10-dev.1", "nightly"), None);
    }
}
