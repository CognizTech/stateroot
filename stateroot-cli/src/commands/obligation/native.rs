//! Native schedules are read on demand. Only an explicit move can pause
//! one native job and bind the corresponding project schedule here.
use super::{actor, dispatch, reconcile_quiet, Ctx, NewObligation};
use crate::{
    cli::{NativeScheduler as Source, ScheduleTarget},
    commands::harness_cli,
};
use anyhow::{bail, ensure, Context, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{json, Value};
use stateroot_core::{
    harness_install::{home_dir, paths},
    local_store::now_rfc3339,
    obligations::{
        self,
        schedule::{self, Timing},
    },
    roots, safe_io,
};
use std::{fs, process::Stdio, time::Duration};

impl Source {
    fn name(self) -> &'static str {
        match self {
            Self::Openclaw => "openclaw",
            Self::Hermes => "hermes",
            Self::Codex => "codex",
        }
    }
    async fn cli(self, args: &[&str]) -> Result<Vec<u8>> {
        let mut cmd = tokio::process::Command::new(harness_cli::program(self.name().as_ref()));
        cmd.arg("cron")
            .args(args)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(0x08000000);
        let output = tokio::time::timeout(Duration::from_secs(30), cmd.output())
            .await
            .context("native scheduler timed out")??;
        ensure!(
            output.status.success(),
            "{} cron {} exited with {}",
            self.name(),
            args[0],
            output.status
        );
        Ok(output.stdout)
    }
    async fn read(self) -> Result<Vec<Value>> {
        let home = home_dir()?;
        let data = match self {
            Self::Openclaw => self.cli(&["list", "--all", "--json"]).await?,
            Self::Hermes => {
                let path = paths::hermes_root(&home).join("cron/jobs.json");
                if !path.try_exists()? {
                    return Ok(vec![]);
                }
                fs::read(path)?
            }
            Self::Codex => {
                let dir = paths::codex_root(&home).join("automations");
                if !dir.try_exists()? {
                    return Ok(vec![]);
                }
                let mut rows = vec![];
                for e in fs::read_dir(dir)? {
                    let path = e?.path().join("automation.toml");
                    if path.is_file() {
                        rows.push(toml::from_str(&fs::read_to_string(path)?)?);
                    }
                }
                return Ok(rows);
            }
        };
        let table: Value =
            serde_json::from_slice(data.strip_prefix(&[239, 187, 191]).unwrap_or(&data))?;
        Ok(table["jobs"]
            .as_array()
            .or_else(|| table.as_array())
            .context("expected a native jobs array")?
            .clone())
    }
    async fn find(self, id: &str) -> Result<Value> {
        let mut matches = self.read().await?.into_iter().filter(|j| j["id"] == id);
        let row = matches.next().context("no native job with that exact ID")?;
        ensure!(matches.next().is_none(), "ambiguous native job ID");
        Ok(row)
    }
}

pub async fn list(source: Option<Source>, json_out: bool) -> Result<()> {
    let mut rows = vec![];
    let mut issues = vec![];
    for src in [Source::Openclaw, Source::Hermes, Source::Codex]
        .into_iter()
        .filter(|s| source.is_none_or(|v| v == *s))
    {
        match src.read().await {
            Ok(native) => {
                for j in native {
                    let enabled = if src == Source::Codex {
                        match j["status"].as_str() {
                            Some("ACTIVE") => Some(true),
                            Some("PAUSED") => Some(false),
                            _ => None,
                        }
                    } else {
                        j["enabled"].as_bool()
                    };
                    let timing = if src == Source::Codex {
                        &j["rrule"]
                    } else {
                        &j["schedule"]
                    };
                    let row = json!({"source":src.name(),"id":j["id"],"name":j["name"],"enabled":enabled,"timing":timing,
                    "next":j.get("next_run_at").or_else(||j.pointer("/state/nextRunAtMs")),"workspace":j.get("workdir").or_else(||j.get("cwds"))});
                    if !json_out {
                        println!(
                            "{} {} · {} · {} · {}",
                            src.name(),
                            j["id"].as_str().unwrap_or("?"),
                            match enabled {
                                Some(true) => "enabled",
                                Some(false) => "disabled",
                                None => "unknown",
                            },
                            j["name"].as_str().unwrap_or(""),
                            timing
                        );
                    }
                    rows.push(row);
                }
            }
            Err(err) => {
                if source.is_some() {
                    return Err(err.context(src.name()));
                }
                issues.push(format!("{}: {err:#}", src.name()));
            }
        }
    }
    if json_out {
        println!("{}", json!({"native":rows,"unavailable":issues}));
    } else {
        if rows.is_empty() {
            println!("no native schedules found");
        }
        for issue in issues {
            eprintln!("{issue}");
        }
    }
    Ok(())
}

fn instant(v: &Value) -> Result<String> {
    if let Some(ms) = v.as_i64() {
        return Ok(DateTime::<Utc>::from_timestamp_millis(ms)
            .context("invalid native timestamp")?
            .to_rfc3339_opts(SecondsFormat::Secs, true));
    }
    obligations::normalize_rfc3339(v.as_str().context("missing native timestamp")?)
        .map_err(anyhow::Error::msg)
}

fn portable(
    source: Source,
    j: &Value,
    tz: Option<&str>,
) -> Result<(String, Timing, Option<String>)> {
    let s = &j["schedule"];
    let task = match source {
        Source::Codex => bail!(
            "Codex automation files are read-only. This client cannot confirm a native pause."
        ),
        Source::Openclaw => {
            ensure!(
                j["payload"]["kind"] == "agentTurn"
                    && j["state"]["runningAtMs"].is_null()
                    && j["delivery"]["mode"].as_str().is_none_or(|m| m == "none"),
                "move requires an idle prompt job without a separate delivery channel"
            );
            &j["payload"]["message"]
        }
        Source::Hermes => {
            let extras = [
                "script",
                "skill",
                "monitor_script",
                "monitor_url",
                "context_from",
            ];
            ensure!(
                !matches!(j["state"].as_str(), Some("completed" | "running" | "error"))
                    && j["no_agent"] != true
                    && extras.iter().all(|key| j[*key].is_null())
                    && j["skills"].as_array().is_none_or(Vec::is_empty)
                    && j["deliver"].as_str().is_none_or(|v| v == "local"),
                "this job has native behavior beyond a scheduled prompt"
            );
            &j["prompt"]
        }
    };
    let (timing, start) = match s["kind"].as_str() {
        Some("at" | "once") => (
            Timing::Once,
            Some(instant(s.get("at").unwrap_or(&s["run_at"]))?),
        ),
        Some("interval" | "every") => {
            let ms = s["everyMs"]
                .as_u64()
                .or_else(|| s["minutes"].as_u64()?.checked_mul(60_000))
                .context("missing interval")?;
            ensure!(
                ms >= 60_000 && ms % 1000 == 0,
                "interval must be whole seconds and at least a minute"
            );
            let next = j
                .pointer("/state/nextRunAtMs")
                .or_else(|| j.get("next_run_at"))
                .filter(|v| !v.is_null())
                .map(instant)
                .transpose()?;
            (Timing::Every { seconds: ms / 1000 }, next)
        }
        Some("cron") => {
            let zone = s["tz"]
                .as_str()
                .or_else(|| s["timezone"].as_str())
                .or(tz)
                .context("supply --timezone with the native job's IANA timezone")?;
            (
                Timing::Cron {
                    expression: s["expr"]
                        .as_str()
                        .context("missing cron expression")?
                        .into(),
                    timezone: zone.into(),
                },
                None,
            )
        }
        _ => bail!("unsupported native timing"),
    };
    if !matches!(timing, Timing::Once) {
        ensure!(
            j["repeat"]["times"].is_null() && j["deleteAfterRun"] != true,
            "limited repeats cannot be transferred as an unlimited schedule"
        );
    }
    let task = task
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .context("missing prompt")?;
    Ok((task.into(), timing, start))
}

pub async fn transfer(
    ctx: &Ctx,
    source: Source,
    id: &str,
    target: ScheduleTarget,
    tz: Option<String>,
    preview: bool,
    json_out: bool,
) -> Result<()> {
    ensure!(
        !id.is_empty()
            && !id.starts_with('-')
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)),
        "use the exact native job ID"
    );
    ctx.require_project()?;
    let mut owner = ctx.clone();
    owner.cwd = roots::retained_storage_owner(&ctx.cwd)?;
    let key = format!("{}-{id}", source.name());
    let path = ctx.config_dir.join("schedules/moved").join(&key);
    let _guard = if preview {
        None
    } else {
        fs::create_dir_all(ctx.config_dir.join("schedules/moved"))?;
        Some(
            safe_io::ResourceMutationGuard::acquire(&path)?
                .context("another transfer is in progress")?,
        )
    };
    let before = source.find(id).await?;
    let (task, timing, start) = portable(source, &before, tz.as_deref())?;
    if let Some(dir) = before["workdir"].as_str() {
        ensure!(
            stateroot_core::path_identity::same_directory(dir.as_ref(), &ctx.cwd)?,
            "run the move in the original workspace"
        );
    }
    let (assign, mut schedule) = dispatch::resolve_target(ctx, &owner, &target, timing, start)?;
    schedule.source = Some(key.clone());
    let due = schedule.first(&now_rfc3339()).map_err(anyhow::Error::msg)?;
    schedule.next(&due, &due).map_err(anyhow::Error::msg)?;
    let operation = format!("native:{key}");
    let existing = obligations::find_by_operation(&owner.cwd, &operation);
    if path.try_exists()? {
        let bound: Value = serde_json::from_slice(&fs::read(&path)?)?;
        let previous = existing
            .as_ref()
            .context("this native job has already moved to another project")?;
        ensure!(
            bound["id"] == previous.id
                && previous.assign.as_ref() == Some(&assign)
                && previous.task == task.trim()
                && previous
                    .schedule
                    .as_ref()
                    .is_some_and(|s| s.peer == schedule.peer
                        && s.fork == schedule.fork
                        && s.timing == schedule.timing
                        && s.fresh == schedule.fresh),
            "the transfer already exists with a different target or definition"
        );
        ensure!(
            schedule::armed(&owner.cwd, &owner.config_dir, previous),
            "the transfer exists but is not active on this installation"
        );
        ensure!(
            before["enabled"] == false,
            "source was re-enabled after transfer. Inspect both schedules before continuing"
        );
        println!("{}", serde_json::to_string(previous)?);
        return Ok(());
    }
    ensure!(
        existing.is_none(),
        "this project already has a transfer for this native job. Inspect it before moving again"
    );
    if preview {
        println!(
            "{}",
            json!({"source":key,"task":task,"schedule":schedule,"assign":assign,"due_at":due,"project":owner.cwd,"will_pause":before["enabled"]==true})
        );
        return Ok(());
    }
    super::service_coverage(&owner)?;
    let enabled = before["enabled"]
        .as_bool()
        .context("native enabled state unavailable")?;
    if enabled {
        let op = if source == Source::Openclaw {
            "disable"
        } else {
            "pause"
        };
        source.cli(&[op, id]).await.context(
            "could not confirm native pause. No local job armed. Check the native scheduler",
        )?;
    }
    let after = source
        .find(id)
        .await
        .context("recheck native pause before retrying. No local job armed")?;
    ensure!(
        after["enabled"] == false
            && before["schedule"] == after["schedule"]
            && before["payload"] == after["payload"]
            && before["prompt"] == after["prompt"]
            && before["last_run_at"] == after["last_run_at"]
            && before["state"]["lastRunAtMs"] == after["state"]["lastRunAtMs"]
            && portable(source, &after, tz.as_deref()).is_ok(),
        "native job changed or pause not confirmed. No local task armed"
    );
    let (task, created) = obligations::add_with_schedule(
        &owner.cwd,
        NewObligation {
            task,
            due_at: Some(due),
            assign: Some(assign),
            plan_id: None,
            operation_id: operation,
            actor: actor(ctx),
        },
        Some(schedule),
    )
    .map_err(anyhow::Error::msg)
    .context("native job paused. Could not record the local schedule")?;
    ensure!(created, "this source has a concurrent transfer");
    safe_io::atomic_replace_json(&path, &json!({"id":task.id}))
        .context("native job paused. Transfer receipt missing")?;
    schedule::arm(&owner.cwd, &owner.config_dir, &task)
        .map_err(anyhow::Error::msg)
        .context("native job paused. Local schedule not armed")?;
    reconcile_quiet(&owner);
    if json_out {
        println!("{}", serde_json::to_string(&task)?);
    } else {
        println!("Moved {key} to {}. Native schedule paused.", task.id);
    }
    Ok(())
}
