//! `stateroot checkpoint` — append an episodic record to the local log.

use serde_json::json;
use stateroot_core::local_store::{self, now_rfc3339};

use super::Ctx;

/// Harness id recorded in local episodic records from the CLI itself.
pub(crate) const LOCAL_HARNESS: &str = "cli";

/// Run `stateroot checkpoint`.
pub fn run_with_actor(
    ctx: &Ctx,
    note_text: &str,
    files: &[String],
    actor: &str,
) -> anyhow::Result<()> {
    ctx.require_project()?;
    let record = json!({
        "ts": now_rfc3339(),
        "harness": actor,
        "note": note_text,
        "files": files,
    });
    local_store::append_episodic(&ctx.cwd, &record)?;
    // The next harness should see who worked last even when no formal
    // handoff exists — stamp the current packet (additive, in place).
    local_store::stamp_handoff_activity(&ctx.cwd, actor, "checkpoint");
    // Lineage is automatic, not agent-remembered: real work that moved the
    // project tree becomes a root here, carrying this note as its reason.
    // `.stateroot/` bookkeeping never creates one.
    let reason = super::truncate(note_text, 160);
    match stateroot_core::roots::snap_if_changed(&ctx.cwd, actor, &reason, None) {
        Ok(stateroot_core::roots::SnapOutcome::Created(manifest, _)) => {
            println!("checkpoint recorded · root {}", &manifest.id[..12]);
        }
        Ok(stateroot_core::roots::SnapOutcome::Unchanged { .. }) => {
            println!("checkpoint recorded");
        }
        Err(err) => {
            if matches!(
                stateroot_core::roots::pending_snapshot(&ctx.cwd),
                Ok(Some(_))
            ) {
                println!("checkpoint recorded · snapshot pending");
                eprintln!("auto-snap skipped: {err}. Pending recovery by the continuity service.");
            } else {
                println!("checkpoint recorded · snapshot unavailable");
                eprintln!("auto-snap failed and retry could not be confirmed: {err}. Run stateroot doctor in this checkout.");
            }
        }
    }
    // Compact digest footer (composed locally).
    if let Some(footer) = super::resume::digest_footer(&ctx.cwd) {
        println!("{footer}");
    }
    super::reconcile_quiet(ctx);
    super::drain_finalize::kick(&ctx.cwd);
    Ok(())
}

/// Append an episodic checkpoint locally (used by hooks and handoff
/// lifecycle events). Always "projected" — the local store is the only
/// destination in this variant. `harness` is the actor the checkpoint is
/// attributed to (the firing harness, or `cli` for lifecycle events).
pub(crate) async fn record_checkpoint(
    ctx: &Ctx,
    harness: &str,
    note_text: &str,
    files: &[String],
) -> anyhow::Result<bool> {
    ctx.require_project()?;
    let record = json!({
        "ts": now_rfc3339(),
        "harness": harness,
        "note": note_text,
        "files": files,
    });
    local_store::append_episodic(&ctx.cwd, &record)?;
    local_store::stamp_handoff_activity(&ctx.cwd, harness, "checkpoint");
    Ok(true)
}
