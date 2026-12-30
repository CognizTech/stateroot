//! StateRoot-owned local harness launches.
//!
//! The command intentionally leaves harness-owned configuration alone. It
//! passes launch policy as argv, which is portable across Unix and Windows and
//! does not depend on aliases, shims, or shell startup files.

use std::path::{Component, Path, PathBuf};
use std::process::Command;

use anyhow::{anyhow, Context as _, Result};
use stateroot_core::skill_federation::{load_registry, normalize_harness, HarnessEntry};

use super::Ctx;

pub(crate) fn is_single_slug(slug: &str) -> bool {
    !slug.is_empty()
        && Path::new(slug)
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

pub(crate) fn canonical_skill_path(ctx: &Ctx, home: &Path, slug: &str) -> Result<PathBuf> {
    if !is_single_slug(slug) {
        anyhow::bail!("skill must be a single StateRoot slug, got `{slug}`");
    }
    for root in [
        ctx.cwd.join(".stateroot/skills"),
        home.join(".stateroot/skills"),
    ] {
        let candidate = root.join(slug);
        if candidate.join("SKILL.md").is_file() {
            return Ok(candidate);
        }
    }
    anyhow::bail!(
        "StateRoot skill `{slug}` is unavailable — not found in this project or user store; \
         run `stateroot skill list` to inspect available packages"
    )
}

fn entry_for(harness: &str) -> Result<(String, HarnessEntry)> {
    let id = normalize_harness(harness);
    let registry = load_registry().map_err(|err| anyhow!(err))?;
    let entry = registry
        .harnesses
        .into_iter()
        .find(|entry| entry.id == id)
        .ok_or_else(|| anyhow!("unknown harness `{harness}`"))?;
    Ok((id, entry))
}

/// Launch one locally installed harness. Pi runs in isolated-skill mode by
/// default; other registry rows keep their declared argv unchanged.
pub fn run(
    ctx: &Ctx,
    harness: &str,
    objective: Option<&str>,
    skills: &[String],
    ambient_skills: bool,
    dry_run: bool,
) -> Result<()> {
    let (id, entry) = entry_for(harness)?;
    let home = stateroot_core::harness_install::home_dir().map_err(|err| anyhow!(err))?;
    let skill_paths = skills
        .iter()
        .map(|slug| canonical_skill_path(ctx, &home, slug))
        .collect::<Result<Vec<_>>>()?;
    let skill_paths = skill_paths
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>();
    let argv = super::harness_cli::launch_argv(
        &id,
        &entry.delegation,
        objective,
        &skill_paths,
        ambient_skills,
        &[],
    )
    .ok_or_else(|| anyhow!("harness `{id}` has no local launch command"))?;
    let (command, args) = argv
        .split_first()
        .ok_or_else(|| anyhow!("harness `{id}` produced an empty launch command"))?;

    let mut launch_ctx = ctx.clone();
    launch_ctx.cwd = stateroot_core::path_identity::native_launch_directory(&ctx.cwd);
    let ctx = &launch_ctx;

    let mut child = Command::new(command);
    super::harness_cli::configure_native(&mut child, &id, objective.is_some())?;
    child.args(args);
    if dry_run {
        println!(
            "{}",
            serde_json::to_string(&serde_json::json!({
                "harness": id,
                "cwd": ctx.cwd,
                "command": command,
                "args": child.get_args().map(|arg| arg.to_string_lossy()).collect::<Vec<_>>(),
                "ambient_skills": ambient_skills,
            }))?
        );
        return Ok(());
    }

    with_execution(ctx, |env| launch(ctx, &id, child.envs(env)))
}

pub(super) fn with_execution(
    ctx: &Ctx,
    run: impl FnOnce(Vec<(String, String)>) -> Result<()>,
) -> Result<()> {
    // Direct native launches share delegation's qualified lifetime/overrides.
    // Dry-run above is read-only; external native configuration stays native.
    let (storage, _execution_lease) = if stateroot_core::local_store::is_stateroot_dir(&ctx.cwd) {
        let owner = stateroot_core::roots::retained_storage_owner(&ctx.cwd)?;
        let admission = if let Some(fork) = stateroot_core::local_store::fork_context(&ctx.cwd) {
            let guard = stateroot_core::roots::fork_operation_guard(&owner, &fork.fork)?;
            stateroot_core::roots::validate_fork_execution(&owner, &fork.fork, &ctx.cwd)?;
            Some(guard)
        } else {
            None
        };
        let (operation, command_lease) = stateroot_core::verification::reserve_execution(&ctx.cwd)
            .map_err(anyhow::Error::msg)?;
        let storage =
            stateroot_core::build_storage::prepare_delegate_execution(&owner, &ctx.cwd, &operation);
        drop(admission);
        (Some(storage), Some(command_lease))
    } else {
        (None, None)
    };
    let environment = storage
        .as_ref()
        .map(|storage| storage.environment())
        .unwrap_or_default();
    let result = run(environment);
    if let Some(storage) = storage {
        let _ = storage.finish();
    }
    result
}

pub(super) fn launch(ctx: &Ctx, id: &str, command: &mut Command) -> Result<()> {
    let status = command
        .current_dir(&ctx.cwd)
        .env("PWD", &ctx.cwd)
        .status()
        .with_context(|| format!("launching {id} via {:?}", command.get_program()))?;
    if !status.success() {
        anyhow::bail!("{id} exited with {status}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use stateroot_core::skill_federation::{build_launch_argv_from_spec, DelegationSpec};

    #[test]
    fn pi_registry_launch_uses_only_explicit_skills() {
        let (_, entry) = entry_for("pi").expect("Pi registry entry");
        assert_eq!(
            build_launch_argv_from_spec(
                &entry.delegation,
                None,
                &["/tmp/state-skill".into()],
                false,
            ),
            Some(vec![
                "pi".into(),
                "--no-skills".into(),
                "--skill".into(),
                "/tmp/state-skill".into(),
            ])
        );
    }

    #[test]
    fn pi_ambient_opt_in_omits_the_isolation_flag() {
        let spec = DelegationSpec {
            command: Some("pi".into()),
            skill_isolation: stateroot_core::skill_federation::SkillIsolationPolicy {
                isolated_by_default: true,
                disable_discovery_arg: "--no-skills".into(),
                explicit_skill_arg: "--skill".into(),
            },
            ..Default::default()
        };
        assert_eq!(
            build_launch_argv_from_spec(&spec, Some("hello"), &[], true),
            Some(vec!["pi".into(), "hello".into()])
        );
    }
}
