//! Git shares its refs and object database between worktrees. A managed
//! fork borrows its owner's namespace. An ordinary worktree owns its own
//! namespace for the lifetime of its Git administration directory.
use super::*;

const PREFIX: &str = "refs/stateroot/";
const LINKED: &str = "refs/stateroot-worktrees/";
const ISOLATED: &str = "refs/stateroot/isolated/latest";

/// Physical names are local. Bundles continue to use portable ref names.
pub struct LineageRefs {
    pub latest: String,
    pub forks: String,
    pub roots: String,
    prefix: String,
}

impl LineageRefs {
    fn new(prefix: String, latest: String) -> Self {
        Self {
            forks: format!("{prefix}forks/"),
            roots: format!("{prefix}roots/"),
            latest,
            prefix,
        }
    }

    /// The old shared refs are retained for historical lookup only.
    pub fn legacy_shared(&self) -> bool {
        self.latest == ISOLATED
    }

    pub fn fork(&self, name: &str) -> String {
        format!("{}{name}", self.forks)
    }

    pub(crate) fn local(&self, reference: &str) -> String {
        match reference.strip_prefix(PREFIX) {
            Some(suffix) => format!("{}{suffix}", self.prefix),
            None => reference.to_owned(),
        }
    }

    pub(crate) fn glob(&self) -> String {
        format!("{}*", self.prefix)
    }
}

fn linked_id(repo: &Repository) -> Result<uuid::Uuid, RootsError> {
    // The same admin directory is used through aliases and worktree moves.
    // A pruned and re-created worktree must never inherit an earlier name.
    let path = repo.path().join("stateroot-lineage-id");
    if !path.try_exists()? {
        let _guard = crate::safe_io::ResourceLock::acquire(path.with_extension("lock"))
            .map_err(crate::safe_io::RefCasError::from)?;
        if !path.try_exists()? {
            crate::safe_io::atomic_replace(&path, uuid::Uuid::now_v7().to_string().as_bytes())?;
        }
    }
    std::fs::read_to_string(path)?.parse().map_err(|_| {
        RootsError::Merge("invalid worktree lineage identity; existing refs retained".into())
    })
}

pub(super) fn owner_repo(
    repo: &Repository,
    context: &local_store::ForkContext,
) -> Result<Repository, RootsError> {
    let Some(owner) = context.owner_worktree.as_deref() else {
        return Ok(Repository::open(repo.commondir())?);
    };
    if !repo.worktrees()?.iter().flatten().any(|name| name == owner) {
        return Err(RootsError::Merge(
            "linked owner registration unavailable".into(),
        ));
    }
    let worktree = repo.find_worktree(owner)?;
    Ok(Repository::open_from_worktree(&worktree)?)
}

pub(super) fn managed_owner(
    repo: &Repository,
    project: &Path,
    context: &local_store::ForkContext,
) -> Result<Repository, RootsError> {
    validate_fork_name(&context.fork)?;
    let owner = owner_repo(repo, context)?;
    let valid = owner
        .workdir()
        .and_then(|dir| registered_worktree_path(dir, &context.fork))
        .and_then(|path| crate::path_identity::resolve_existing_dir(&path))
        .is_some_and(|path| crate::path_identity::same_directory(&path, project).unwrap_or(false));
    if context.schema != "stateroot.fork-context.v1"
        || !valid
        || git2::Worktree::open_from_repository(repo)?.name() != Some(context.fork.as_str())
    {
        return Err(RootsError::Merge(
            "fork context does not match its Git worktree and owner registration".into(),
        ));
    }
    Ok(owner)
}

/// Resolve the ref namespace once per operation, including managed forks
/// created from an independently initialized linked checkout.
pub fn lineage_refs(repo: &Repository) -> Result<LineageRefs, RootsError> {
    if repo.is_worktree() {
        let project = repo
            .workdir()
            .ok_or_else(|| RootsError::Merge("missing worktree".into()))?;
        if local_store::root(project)
            .join("local/fork-context.json")
            .try_exists()?
        {
            let ctx = local_store::fork_context(project)
                .ok_or_else(|| RootsError::Merge("unreadable fork context".into()))?;
            return owner_refs(&managed_owner(repo, project, &ctx)?);
        }
        if repo.path().join("stateroot-managed").try_exists()? {
            return Err(RootsError::Merge(
                "missing managed fork context; retained lineage unchanged".into(),
            ));
        }
        let name = git2::Worktree::open_from_repository(repo)?;
        if let Some(name) = name.name() {
            if repo
                .refname_to_id(&format!("{FORKS_REF_PREFIX}{name}"))
                .is_ok()
            {
                return Err(RootsError::Merge(
                    "registered fork context unavailable; refusing to change lineage".into(),
                ));
            }
        }
    }
    owner_refs(repo)
}

pub(super) fn owner_refs(repo: &Repository) -> Result<LineageRefs, RootsError> {
    if repo.is_worktree() {
        let prefix = format!("{LINKED}{}/", linked_id(repo)?.simple());
        let latest = format!("{prefix}latest");
        return Ok(LineageRefs::new(prefix, latest));
    }
    let latest = if mixed_legacy_history(repo)? {
        ISOLATED
    } else {
        LATEST_REF
    };
    Ok(LineageRefs::new(PREFIX.into(), latest.into()))
}

// Old versions could advance the primary tip from another project. Never
// implicitly export that history by parenting a fresh capture on top of it.
// Retain all existing Git references, including the old tip, for inspection.
// Cache a proven clean ancestor so normal saves inspect only new commits.
fn mixed_legacy_history(repo: &Repository) -> Result<bool, RootsError> {
    match repo.find_reference(ISOLATED) {
        Ok(_) => return Ok(true),
        Err(e) if e.code() == git2::ErrorCode::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    let Some(dir) = repo.workdir() else {
        return Ok(false);
    };
    let cache = repo.path().join("stateroot/lineage-check");
    // An independent linked checkout may already have been pruned. Its
    // commits can still be parents of the old shared ref.
    let tip = match repo.refname_to_id(LATEST_REF) {
        Ok(id) => id,
        Err(e) if e.code() == git2::ErrorCode::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    let Some(id) =
        local_store::read_manifest(dir)?.and_then(|v| v["project_id"].as_str().map(str::to_owned))
    else {
        return Ok(false);
    };
    let checked = std::fs::read_to_string(&cache).unwrap_or_default();
    let last = checked.strip_prefix(&format!("{id} ")).unwrap_or_default();
    if last == "mixed" {
        return Ok(true);
    }
    let mut pending = vec![tip];
    let mut seen = std::collections::HashSet::new();
    let mut mixed = false;
    let known = last.parse::<git2::Oid>().ok();
    if known == Some(tip) {
        return Ok(false);
    }
    while let Some(oid) = pending.pop() {
        if known == Some(oid) || !seen.insert(oid) {
            continue;
        }
        let commit = repo.find_commit(oid)?;
        if recorded_project(repo, &commit)?.is_some_and(|project| project != id) {
            mixed = true;
            break;
        }
        pending.extend(commit.parent_ids());
    }
    let value = if mixed {
        "mixed".into()
    } else {
        tip.to_string()
    };
    // This is a disposable speed-up, never the sole copy of evidence.
    let _ = crate::safe_io::atomic_replace(&cache, format!("{id} {value}").as_bytes());
    Ok(mixed)
}

pub(crate) fn recorded_project(
    repo: &Repository,
    commit: &git2::Commit<'_>,
) -> Result<Option<String>, RootsError> {
    let entry = match commit
        .tree()?
        .get_path(Path::new(".stateroot/manifest.json"))
    {
        Ok(entry) => entry,
        Err(error) if error.code() == git2::ErrorCode::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let blob = repo.find_blob(entry.id())?;
    let json: Value = serde_json::from_slice(blob.content())?;
    Ok(json["project_id"].as_str().map(str::to_owned))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linked_trunks_and_managed_forks_publish_only_to_their_owner() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("primary");
        let b = tmp.path().join("ordinary");
        let repo = Repository::init(&a).unwrap();
        let set_id = |path: &Path, id: &str| {
            std::fs::create_dir_all(path.join(".stateroot")).unwrap();
            std::fs::write(
                path.join(".stateroot/manifest.json"),
                json!({"schema_version":local_store::SCHEMA_MANIFEST_V1,"project_id":id})
                    .to_string(),
            )
            .unwrap();
        };
        set_id(&a, "public");
        std::fs::write(a.join("file"), "public").unwrap();
        let first = create_root(&a, "cli", "initial", None).unwrap().0;
        let base = repo.find_commit(first.id.parse().unwrap()).unwrap();
        let branch = repo.branch("private", &base, false).unwrap();
        let mut opts = git2::WorktreeAddOptions::new();
        opts.reference(Some(branch.get()));
        repo.worktree("ordinary", &b, Some(&opts)).unwrap();
        assert_eq!(latest_root(&b).unwrap(), None);
        set_id(&b, "private");
        std::fs::write(b.join("file"), "private").unwrap();
        let private = create_root(&b, "cli", "private", None).unwrap().0;
        assert!(private.parents.is_empty());
        assert_eq!(latest_root(&a).unwrap(), Some(first.id.clone()));
        assert!(resolve_hash(&a, &private.id).is_err());
        assert!(resolve_hash(&b, &first.id).is_err());
        assert_ne!(
            lineage_refname_checked(&a).unwrap(),
            lineage_refname_checked(&b).unwrap()
        );
        let wt = tmp.path().join("worker");
        let (_, left) = fork_root(&a, &first.id, Some("worker"), "cli").unwrap();
        let (_, right) = fork_root(&b, &private.id, Some("worker"), "cli").unwrap();
        assert_ne!(left, right);
        fork_materialize(&b, "worker", &wt, None).unwrap();
        assert_eq!(
            retained_storage_owner(&wt).unwrap(),
            b.canonicalize().unwrap()
        );
        assert_eq!(lineage_refname_checked(&wt).unwrap(), right);
        std::fs::write(wt.join("file"), "private change").unwrap();
        let worker = create_root(&wt, "cli", "worker", None).unwrap().0;
        assert_eq!(worker.parents, std::slice::from_ref(&private.id));
        let prepared = prepare_merge_attempt(&b, &["worker".into()], "cli").unwrap();
        let merged = continue_merge_attempt(&b, &prepared.id, &[]).unwrap().0;
        assert_eq!(merged.parents, [private.id.clone(), worker.id]);
        assert_eq!(latest_root(&a).unwrap(), Some(first.id.clone()));
        assert_eq!(repo.refname_to_id(&left).unwrap(), base.id());
        assert_eq!(std::fs::read_to_string(a.join("file")).unwrap(), "public");
        assert_eq!(
            std::fs::read_to_string(b.join("file")).unwrap(),
            "private change"
        );
        // Emulate an older writer switching to the wrong project and back.
        let mixed = commit_root(
            &repo,
            base.tree_id(),
            &[private.id.parse().unwrap()],
            "legacy",
        )
        .unwrap();
        repo.reference(LATEST_REF, mixed, true, "legacy").unwrap();
        repo.reference(
            &format!("{ROOTS_REF_PREFIX}{}", private.id),
            private.id.parse().unwrap(),
            true,
            "legacy",
        )
        .unwrap();
        assert_eq!(latest_root(&a).unwrap(), None);
        let repaired = create_root(&a, "cli", "repair", None).unwrap().0;
        assert!(repaired.parents.is_empty());
        assert_eq!(repo.refname_to_id(LATEST_REF).unwrap(), mixed);
        assert_eq!(latest_root(&a).unwrap(), Some(repaired.id));
        assert_eq!(latest_root(&b).unwrap(), Some(merged.id));
        assert!(resolve_hash(&a, &private.id).is_err());
        assert!(lineage_projection(&a).unwrap()["roots"]
            .as_array()
            .unwrap()
            .iter()
            .all(|root| root["id"] != private.id));
        assert_eq!(get_root(&a, &first.id).unwrap().id, first.id);
    }

    #[test]
    fn legacy_ancestry_is_checked_even_without_a_remaining_worktree() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path();
        let repo = Repository::init(project).unwrap();
        let tree = |id: &str| {
            std::fs::create_dir_all(project.join(".stateroot")).unwrap();
            std::fs::write(
                project.join(".stateroot/manifest.json"),
                json!({"schema_version":local_store::SCHEMA_MANIFEST_V1,"project_id":id})
                    .to_string(),
            )
            .unwrap();
            build_tree(&repo, project).unwrap().tree
        };
        let foreign = commit_root(&repo, tree("foreign"), &[], "old").unwrap();
        let legacy = commit_root(&repo, tree("local"), &[foreign], "legacy").unwrap();
        repo.reference(LATEST_REF, legacy, false, "legacy").unwrap();
        assert_eq!(latest_root(project).unwrap(), None);
        let current = create_root(project, "cli", "repair", None).unwrap().0;
        assert!(current.parents.is_empty());
        assert_eq!(repo.refname_to_id(LATEST_REF).unwrap(), legacy);
        assert_eq!(latest_root(project).unwrap(), Some(current.id));
    }
}
