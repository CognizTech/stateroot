//! Portable packages pin identity, not a mutable root tip. Reuse native
//! fork/owner validation: a path alone cannot identify a restored checkout.
use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use stateroot_core::{local_store, path_identity, roots};

const TOKEN_PREFIX: &str = "stateroot.plugin-binding.v1.";

pub(super) fn require_absolute(path: &Path) -> Result<()> {
    let portable = path_identity::normalize_host_path(&path.to_string_lossy());
    let bytes = portable.as_bytes();
    ensure!(
        path.is_absolute()
            || portable.starts_with('/')
            || (bytes.get(1..3) == Some(b":/") && bytes[0].is_ascii_alphabetic()),
        "expected an absolute checkout path"
    );
    Ok(())
}

fn directory(path: &Path) -> Result<PathBuf> {
    require_absolute(path)?;
    let resolved =
        path_identity::resolve_existing_dir(path).context("checkout directory unavailable")?;
    ensure!(resolved.is_absolute(), "unresolved foreign checkout path");
    Ok(resolved.canonicalize()?)
}

pub fn identify(project: &Path) -> Result<String> {
    binding(&directory(project)?)
}

fn binding(project: &Path) -> Result<String> {
    let manifest =
        local_store::read_manifest(project)?.context("missing StateRoot project manifest")?;
    ensure!(
        manifest["schema_version"] == local_store::SCHEMA_MANIFEST_V1,
        "unsupported project manifest"
    );
    let id = manifest["project_id"]
        .as_str()
        .filter(|id| !id.trim().is_empty())
        .context("missing project identity")?;
    let lineage = roots::lineage_refname_checked(project)?;
    if project.join(".git").try_exists()? {
        let owner = roots::retained_storage_owner(project)?;
        let trunk = path_identity::same_directory(project, &owner)?;
        let refs = roots::lineage_refs(&git2::Repository::open(&owner)?)?;
        ensure!(
            trunk == (lineage == refs.latest),
            "checkout and fork context disagree"
        );
        if !trunk {
            let fork = lineage
                .strip_prefix(&refs.forks)
                .context("unknown checkout lineage")?;
            roots::validate_fork_execution(&owner, fork, project)?;
        }
    } else {
        // init_skeleton also supports a standalone non-Git project.
        ensure!(lineage == roots::LATEST_REF, "missing fork checkout");
        // A valid nested project can have a different parent repository.
        // Reject a displaced fork that still shares a parent identity.
        if let Some(enclosing) = project.parent().and_then(local_store::find_project_root) {
            let parent =
                local_store::read_manifest(&enclosing)?.context("unreadable parent manifest")?;
            ensure!(parent["project_id"] != id, "unverified nested checkout");
        }
    }
    let checkout_key = path_identity::equivalent_project_key(project);
    let mut hasher = Sha256::new();
    hasher.update(TOKEN_PREFIX);
    // Local project IDs are path-derived. A fresh init at the same path must
    // invalidate a package even if it happens within the same timestamp tick.
    for path in [project.to_path_buf(), local_store::root(project)] {
        let metadata = std::fs::metadata(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            hasher.update(metadata.ino().to_be_bytes());
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            hasher.update(metadata.creation_time().to_be_bytes());
        }
    }
    for field in [id, &checkout_key, &lineage] {
        hasher.update((field.len() as u64).to_be_bytes());
        hasher.update(field.as_bytes());
    }
    Ok(format!("{TOKEN_PREFIX}{:x}", hasher.finalize()))
}

pub fn resolve(project: &Path, expected: &str, event_cwd: Option<&Path>) -> Result<PathBuf> {
    let bound = directory(project)?;
    ensure!(
        binding(&bound)? == expected,
        "stale or foreign StateRoot package; rebuild for this checkout"
    );
    if let Some(raw) = event_cwd {
        let cwd = directory(raw)?;
        let root =
            local_store::find_project_root(&cwd).context("event outside a StateRoot project")?;
        ensure!(
            path_identity::same_directory(&root, &bound)?,
            "event belongs to another checkout or fork"
        );
        for parent in cwd.ancestors().take_while(|p| *p != root) {
            ensure!(
                !parent.join(".git").try_exists()?,
                "event belongs to a nested Git checkout"
            );
        }
    }
    Ok(bound)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkout_binding_tracks_project_and_fork_but_not_root_tip() {
        let tmp = tempfile::tempdir().unwrap();
        let trunk = tmp.path().join("trunk");
        std::fs::create_dir_all(&trunk).unwrap();
        local_store::init_skeleton(&trunk, "fixture", "fixture", "owner").unwrap();
        let token = identify(&trunk).unwrap();
        let (base, _) = roots::create_root(&trunk, "cli", "base", None).unwrap();
        let (fork_id, _) = roots::fork_root(&trunk, &base.id, Some("work"), "cli").unwrap();
        let fork = roots::managed_worktree_path(&trunk, &fork_id).unwrap();
        roots::fork_materialize(&trunk, &fork_id, &fork, None).unwrap();
        let sub = fork.join("src/deep");
        std::fs::create_dir_all(&sub).unwrap();
        let fork_token = identify(&fork).unwrap();
        assert_ne!(token, fork_token);
        assert_eq!(
            resolve(&fork, &fork_token, Some(&sub)).unwrap(),
            fork.canonicalize().unwrap()
        );
        assert!(resolve(&trunk, &token, Some(&sub)).is_err());
        assert!(resolve(&fork, &token, None).is_err());
        assert!(resolve(&fork, &fork_token, Some(Path::new("."))).is_err());
        std::fs::write(trunk.join("readme.txt"), "new work").unwrap();
        roots::create_root(&trunk, "cli", "changed", None).unwrap();
        assert_eq!(identify(&trunk).unwrap(), token);
        std::fs::write(fork.join(".stateroot/local/fork-context.json"), b"{}").unwrap();
        assert!(identify(&fork).is_err());
        std::fs::remove_file(fork.join(".stateroot/local/fork-context.json")).unwrap();
        assert!(identify(&fork).is_err());
    }
}
