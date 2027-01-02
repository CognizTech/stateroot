//! `stateroot usage` — on-demand local usage report (human and JSON).

use stateroot_core::usage::{self, UsageQuery};

use super::Ctx;

pub fn run(ctx: &Ctx, query: UsageQuery, json: bool) -> anyhow::Result<()> {
    ctx.require_project()?;
    let home = usage::native_home().map_err(|e| anyhow::anyhow!(e))?;
    let report = usage::collect(&ctx.cwd, &home, &query).map_err(|e| anyhow::anyhow!(e))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    print_human(&report);
    Ok(())
}

fn print_human(report: &usage::UsageReport) {
    println!("usage  schema {}", report.schema);
    println!(
        "coverage  {}  tokens={}  turns={}  coordination={}",
        report.coverage.state,
        report.coverage.tokens,
        report.coverage.turns,
        report.coverage.coordination
    );
    for note in &report.coverage.notes {
        println!("  note  {note}");
    }
    match &report.tokens {
        Some(tokens) => {
            println!(
                "tokens  raw_input={}  cached_input={}  uncached_input={}  output={}",
                show(tokens.raw_input),
                show(tokens.cached_input),
                show(tokens.uncached_input),
                show(tokens.output)
            );
        }
        None => println!("tokens  unavailable"),
    }
    println!(
        "turns  human={}  peer={}  unknown={}  model_calls={}",
        show(report.turns.human),
        show(report.turns.peer),
        show(report.turns.unknown),
        show(report.turns.model_calls)
    );
    println!(
        "coordination  messages={}  wake_requests={}  native_acceptances={}  presentations={}",
        show(report.coordination.messages),
        show(report.coordination.wake_requests),
        show(report.coordination.native_acceptances),
        show(report.coordination.presentations)
    );
    if let Some(price) = &report.price {
        println!("price  {}  ({})", price.currency_units, price.basis);
    } else {
        println!("price  omitted — supply explicit --input-rate and --output-rate to estimate");
    }
    println!(
        "sessions  showing {} of {} (offset {})",
        report.sessions.len(),
        report.page.total,
        report.page.offset
    );
    for row in &report.sessions {
        let tokens = match &row.tokens {
            Some(t) => format!(
                "in={} cached={} out={}",
                show(t.raw_input),
                show(t.cached_input),
                show(t.output)
            ),
            None => row
                .token_coverage
                .clone()
                .unwrap_or_else(|| "unavailable".into()),
        };
        println!(
            "  {}  {}  {}  human={} peer={}",
            row.harness,
            row.session,
            tokens,
            show(row.turns.human),
            show(row.turns.peer)
        );
    }
}

fn show(value: Option<u64>) -> String {
    value
        .map(|n| n.to_string())
        .unwrap_or_else(|| "unavailable".into())
}
