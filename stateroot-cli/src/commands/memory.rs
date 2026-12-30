//! `stateroot memory …` — curated hot-apex + FTS recall.

use anyhow::Result;
use stateroot_core::{hot_apex, memory_federation, memory_index};

use super::{compiler, Ctx};

fn home() -> Result<std::path::PathBuf> {
    stateroot_core::harness_install::home_dir().map_err(|e| anyhow::anyhow!(e))
}

/// `stateroot memory compact` — pain-driven hot-apex compaction: the oldest
/// entries demote into the tier-2 wiki archive (deterministic floor);
/// `--synthesis` appends an LLM digest of the batch when a key is present.
/// Writes auto-compact at 95% full; `--to N` drains to a chosen watermark.
pub async fn compact(
    ctx: &Ctx,
    target: &str,
    dry_run: bool,
    synthesis: bool,
    to: Option<u8>,
) -> Result<()> {
    ctx.require_project()?;
    let home = home()?;
    let report = match to {
        Some(pct) => {
            anyhow::ensure!((1..=99).contains(&pct), "--to must be between 1 and 99");
            hot_apex::compact_to_percent(&ctx.cwd, &home, target, pct as usize, dry_run)?
        }
        None => hot_apex::compact_for_capacity(&ctx.cwd, &home, target, 0, dry_run)?,
    };
    println!(
        "apex compact: {} entries demoted · {} chars freed · archive {}{}",
        report.demoted_entries.len(),
        report.freed_chars,
        report.archive.display(),
        if report.note.is_empty() {
            String::new()
        } else {
            format!(" · {}", report.note)
        }
    );
    if synthesis && !dry_run && !report.demoted_entries.is_empty() {
        match compiler::resolved_endpoint() {
            Some(endpoint) => {
                let batch = report.demoted_entries.join("\n- ");
                let summary = compiler::call_provider(
                    ctx,
                    &endpoint,
                    "You are the StateRoot memory compactor. Summarize the archived memory entries into one compact paragraph (max 600 chars), preserving every durable fact, decision, and preference. No invention; empty stays empty. Prose only, no preamble.",
                    &format!("- {batch}"),
                )
                .await?;
                hot_apex::append_synthesized_summary(&ctx.cwd, &summary)?;
                println!("synthesized summary appended to the archive");
            }
            None => println!(
                "synthesis skipped — no API key (DEEPSEEK_API_KEY/OPENAI_API_KEY); deterministic demotion intact"
            ),
        }
    }
    Ok(())
}

fn print_result(r: &hot_apex::MutationResult) {
    if r.success {
        if r.noop {
            println!("noop — already present ({})", r.usage);
        } else {
            println!(
                "ok — {}{}",
                r.usage,
                r.path
                    .as_ref()
                    .map(|p| format!(" → {}", p.display()))
                    .unwrap_or_default()
            );
        }
    } else {
        println!("error: {}", r.error.as_deref().unwrap_or("unknown"));
        println!("usage: {}", r.usage);
        if let Some(entries) = &r.current_entries {
            println!("current entries ({}):", entries.len());
            for (i, e) in entries.iter().enumerate() {
                println!("  {}. {e}", i + 1);
            }
        }
    }
}

/// `stateroot memory add --target memory|user [--private] <content>`
pub fn add(ctx: &Ctx, target: &str, content: &str, private: bool) -> Result<()> {
    ctx.require_project()?;
    let home = home()?;
    hot_apex::ensure_migrated(&ctx.cwd, &home);
    let r =
        hot_apex::add(&ctx.cwd, &home, target, content, private).map_err(|e| anyhow::anyhow!(e))?;
    let _ = memory_index::rebuild_if_needed(&ctx.cwd, &home);
    print_result(&r);
    if !r.success {
        anyhow::bail!("memory add failed");
    }
    Ok(())
}

/// `stateroot memory replace --target … --old <needle> <content>`
pub fn replace(ctx: &Ctx, target: &str, old: &str, content: &str, private: bool) -> Result<()> {
    ctx.require_project()?;
    let home = home()?;
    let r = hot_apex::replace(&ctx.cwd, &home, target, old, content, private)
        .map_err(|e| anyhow::anyhow!(e))?;
    let _ = memory_index::rebuild_if_needed(&ctx.cwd, &home);
    print_result(&r);
    if !r.success {
        anyhow::bail!("memory replace failed");
    }
    Ok(())
}

/// `stateroot memory remove --target … <old>`
pub fn remove(ctx: &Ctx, target: &str, old: &str) -> Result<()> {
    ctx.require_project()?;
    let home = home()?;
    let r = hot_apex::remove(&ctx.cwd, &home, target, old).map_err(|e| anyhow::anyhow!(e))?;
    let _ = memory_index::rebuild_if_needed(&ctx.cwd, &home);
    print_result(&r);
    if !r.success {
        anyhow::bail!("memory remove failed");
    }
    Ok(())
}

/// `stateroot memory show [--target memory|user]`
pub fn show(ctx: &Ctx, target: &str) -> Result<()> {
    ctx.require_project()?;
    let home = home()?;
    hot_apex::ensure_migrated(&ctx.cwd, &home);
    print!(
        "{}",
        hot_apex::show(&ctx.cwd, &home, target).map_err(|e| anyhow::anyhow!(e))?
    );
    Ok(())
}

/// `stateroot memory recall <query> [--limit N]`
pub fn recall(ctx: &Ctx, query: &str, limit: usize) -> Result<()> {
    ctx.require_project()?;
    let home = home()?;
    hot_apex::ensure_migrated(&ctx.cwd, &home);
    let report = memory_index::search_report(&ctx.cwd, &home, query, limit, true);
    if let Some(detail) = &report.index_detail {
        eprintln!(
            "recall index {:?}: {detail}; raw evidence searched independently",
            report.index_state
        );
    }
    if report.raw_coverage.partial {
        eprintln!(
            "raw observation coverage partial: {} files, {} bytes read",
            report.raw_coverage.files_read, report.raw_coverage.bytes_read
        );
        for detail in &report.raw_coverage.diagnostics {
            eprintln!("  {detail}");
        }
        if report.raw_coverage.diagnostics_omitted > 0 {
            eprintln!(
                "  {} further coverage details omitted",
                report.raw_coverage.diagnostics_omitted
            );
        }
    }
    if report.hits.is_empty() {
        println!("no hits for {query:?} in searched sources");
        if let Some(detail) = report.index_detail {
            return Err(anyhow::anyhow!(detail));
        }
        return Ok(());
    }
    let hits = report.hits;
    for hit in hits {
        let priv_mark = if hit.private { " [private]" } else { "" };
        let raw_mark = if hit.kind == "observation" {
            " (raw observation)"
        } else {
            ""
        };
        let stale_mark = if hit.stale { " [stale]" } else { "" };
        println!(
            "[{} | {} | score={:.3}]{priv_mark}{raw_mark}{stale_mark}",
            hit.kind, hit.path, hit.score
        );
        if hit.kind == "transcript" {
            println!("  source: {} · native session {}", hit.source, hit.path);
        } else if hit.kind == "observation" {
            println!(
                "  source: {} · `observations show {}`",
                hit.source, hit.path
            );
        }
        if hit.stale {
            println!("  freshness: stale — committed fallback; current source not verified");
        }
        // Core already bounds around the match; another prefix cap can hide it.
        println!("  {}\n", hit.text);
    }
    Ok(())
}

/// `stateroot memory sync [--harness claude|codex|codebuddy|openclaw] [--dry-run] [--push]`
pub fn sync(ctx: &Ctx, harness: Option<&str>, dry_run: bool, push: bool) -> Result<()> {
    ctx.require_project()?;
    let home = home()?;
    if push {
        return sync_push(ctx, &home, dry_run);
    }
    if let Some(h) = harness {
        if !memory_federation::HARNESSES.contains(&h) {
            anyhow::bail!(
                "unknown harness {h:?} — expected {}",
                memory_federation::HARNESSES.join(" | ")
            );
        }
    }
    let report = memory_federation::sync_pull(&ctx.cwd, &home, harness, dry_run)
        .map_err(|e| anyhow::anyhow!(e))?;
    if !dry_run {
        let _ = memory_index::rebuild_if_needed(&ctx.cwd, &home);
    }
    if report.sources.is_empty() {
        println!("no harness memory found to import");
        return Ok(());
    }
    for src in &report.sources {
        println!(
            "{}: {} found · {} imported · {} duplicates · {} conflicts{}",
            src.harness,
            src.found,
            src.imported,
            src.duplicates,
            src.conflicts,
            if dry_run { " (dry-run)" } else { "" }
        );
    }
    Ok(())
}

fn sync_push(ctx: &Ctx, home: &std::path::Path, dry_run: bool) -> Result<()> {
    let results =
        memory_federation::sync_push(&ctx.cwd, home, dry_run).map_err(|e| anyhow::anyhow!(e))?;
    if results.is_empty() {
        println!("no harness memory homes found to push into");
        return Ok(());
    }
    for r in &results {
        let status = match r.status.as_str() {
            "written" => "written",
            "updated" => "updated (managed)",
            "conflict" => "conflict — unmanaged file left untouched",
            _ => "would write (dry-run)",
        };
        println!(
            "{}: {} ({} bytes) — {}",
            r.harness,
            r.target.display(),
            r.bytes,
            status
        );
    }
    Ok(())
}
