//! `stateroot learnings …` + `stateroot learn record` — local learnings with
//! lifecycle and deterministic distiller (M3).

use anyhow::Result;
use stateroot_core::learnings as core;

use super::learn::resolve_scope;
use super::{truncate, Ctx};

fn home() -> Result<std::path::PathBuf> {
    stateroot_core::harness_install::home_dir().map_err(|e| anyhow::anyhow!(e))
}

/// `stateroot learnings list [--user|--workspace|--domain <slug>] [--status S]`
pub fn list(
    ctx: &Ctx,
    user: bool,
    workspace: bool,
    domain: Option<&str>,
    status: Option<&str>,
    json: bool,
) -> Result<()> {
    ctx.require_project()?;
    let home = home()?;
    let scope = resolve_scope(user, workspace, domain)?;
    let learnings = core::read_scope(&ctx.cwd, &home, &scope);
    let filtered: Vec<_> = learnings
        .iter()
        .filter(|l| status.map(|s| l.status == s).unwrap_or(true))
        .collect();
    if json {
        println!("{}", serde_json::to_string_pretty(&filtered)?);
        return Ok(());
    }
    if filtered.is_empty() {
        println!(
            "no learnings ({scope} scope{})",
            status.map(|s| format!(", status {s}")).unwrap_or_default()
        );
        return Ok(());
    }
    println!("Learnings ({scope} scope):");
    for l in filtered {
        let superseded = if l.superseded_by.is_empty() {
            String::new()
        } else {
            format!("; superseded_by {}", l.superseded_by)
        };
        println!(
            "  {} [{}; {:.2}; {}{}] {} — {}",
            l.id,
            l.status,
            l.confidence,
            l.category,
            superseded,
            truncate(&l.statement, 80),
            l.sources
        );
    }
    Ok(())
}

/// Read a full saved rule without requiring index availability.
pub fn show(
    ctx: &Ctx,
    id: &str,
    user: bool,
    workspace: bool,
    domain: Option<&str>,
    json: bool,
) -> Result<()> {
    ctx.require_project()?;
    let scope = resolve_scope(user, workspace, domain)?;
    let learning = core::read_scope(&ctx.cwd, &home()?, &scope)
        .into_iter()
        .find(|learning| learning.id == id)
        .ok_or_else(|| anyhow::anyhow!("no learning '{id}' in {scope} scope"))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&learning)?);
    } else {
        println!(
            "{} [{}; {}; {}]\n{}\nSources: {}",
            learning.id,
            learning.scope,
            learning.status,
            learning.label,
            learning.statement,
            learning.sources
        );
        if !learning.superseded_by.is_empty() {
            println!(
                "Superseded by: {} (historical; not the current choice)",
                learning.superseded_by
            );
        }
    }
    Ok(())
}

/// `stateroot learnings accept <id> …`
pub fn accept(
    ctx: &Ctx,
    id: &str,
    user: bool,
    workspace: bool,
    domain: Option<&str>,
) -> Result<()> {
    ctx.require_project()?;
    let home = home()?;
    let scope = resolve_scope(user, workspace, domain)?;
    if core::promote(&ctx.cwd, &home, &scope, id).map_err(|e| anyhow::anyhow!(e))? {
        println!("learning {id} promoted to active ({scope})");
    } else {
        println!("no candidate learning '{id}' in {scope} scope");
    }
    Ok(())
}

/// `stateroot learnings reject <id> …`
pub fn reject(
    ctx: &Ctx,
    id: &str,
    user: bool,
    workspace: bool,
    domain: Option<&str>,
) -> Result<()> {
    ctx.require_project()?;
    let home = home()?;
    let scope = resolve_scope(user, workspace, domain)?;
    if core::reject(&ctx.cwd, &home, &scope, id).map_err(|e| anyhow::anyhow!(e))? {
        println!("learning {id} rejected (archived in _rejected.md)");
    } else {
        println!("no candidate learning '{id}' in {scope} scope");
    }
    Ok(())
}

/// `stateroot learnings edit <id> --statement <text> …`
pub fn edit(
    ctx: &Ctx,
    id: &str,
    statement: &str,
    user: bool,
    workspace: bool,
    domain: Option<&str>,
) -> Result<()> {
    ctx.require_project()?;
    let home = home()?;
    let scope = resolve_scope(user, workspace, domain)?;
    if core::edit(&ctx.cwd, &home, &scope, id, statement).map_err(|e| anyhow::anyhow!(e))? {
        println!("learning {id} updated");
    } else {
        println!("no learning '{id}' in {scope} scope");
    }
    Ok(())
}

/// `stateroot learnings import-taste` — pull Command Code's own taste store in
/// as candidates. Pull-only: `.commandcode/taste/**` is never written.
pub fn import_taste(ctx: &Ctx, dry_run: bool, json_out: bool) -> Result<()> {
    ctx.require_project()?;
    let home = home()?;
    let report = stateroot_core::taste_federation::pull(&ctx.cwd, &home, dry_run);
    if json_out {
        println!(
            "{}",
            serde_json::json!({
                "harness": stateroot_core::taste_federation::HARNESS,
                "dry_run": dry_run,
                "imported": report.imported,
                "unchanged": report.unchanged,
                "notes": report.notes,
            })
        );
        return Ok(());
    }
    for line in &report.notes {
        println!("{line}");
    }
    if dry_run {
        println!(
            "import-taste (dry run): {} candidate(s) would be imported, {} already present",
            report.imported, report.unchanged
        );
    } else {
        println!(
            "import-taste: {} candidate(s) imported, {} already present — review with `stateroot learnings list --status candidate`",
            report.imported, report.unchanged
        );
    }
    Ok(())
}

/// `stateroot learnings distill` — mine episodic + spool into the wiki inbox
/// (deterministic compile). Does not activate learnings; taste stays on
/// `learn record`.
pub fn distill(ctx: &Ctx) -> Result<()> {
    ctx.require_project()?;
    let home = home()?;
    let added = core::distill_to_inbox(&ctx.cwd, &home).map_err(|e| anyhow::anyhow!(e))?;
    if added > 0 {
        let _ = stateroot_core::wiki::append_log(
            &ctx.cwd,
            &format!("learnings distill: {added} bullet(s) → inbox"),
        );
    }
    let _ = stateroot_core::memory_index::rebuild_if_needed(&ctx.cwd, &home);
    if added == 0 {
        println!("distill: no new notes");
    } else {
        println!("distill: {added} note(s) → wiki/pages/_inbox.md");
    }
    Ok(())
}
