//! Shared checkout-local review for a prepared reconciliation. No fold or
//! workspace creation on the request path. Readers only compare frozen Git trees.
use super::*;
use crate::safe_io::ResourceMutationGuard;

/// Held until the hook has flushed a complete brief. Dropping the claim
/// without recording it makes the same review eligible on the next prompt.
pub struct MergeBrief {
    pub text: String,
    project: PathBuf,
    path: PathBuf,
    key: String,
    _guard: ResourceMutationGuard,
}

impl MergeBrief {
    pub fn record(&self) -> std::io::Result<()> {
        crate::safe_io::atomic_replace(&self.path, self.key.as_bytes())
    }
    pub fn current(&self) -> bool {
        review(&self.project).is_some_and(|(_, _, key)| key == self.key)
    }
}

fn review(project: &Path) -> Option<(MergeAttempt, String, String)> {
    let mut ids = std::fs::read_dir(merge_attempt_dir(project))
        .ok()?
        .filter_map(Result::ok)
        .filter(|file| file.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter_map(|file| file.strip_suffix(".json").map(str::to_owned))
        .filter(|name| {
            name.starts_with("ma-")
                && name
                    .bytes()
                    .all(|c| c.is_ascii_hexdigit() || c == b'-' || c == b'm')
        })
        .collect::<Vec<_>>();
    if ids.is_empty() || local_store::fork_context(project).is_some() {
        return None;
    }
    ids.sort_unstable();
    let repo = Repository::open(project).ok()?;
    let trunk = repo
        .refname_to_id(&lineage_refs(&repo).ok()?.latest)
        .ok()?
        .to_string();
    for id in ids.into_iter().rev() {
        let Ok(attempt) = read_merge_attempt(project, &id) else {
            continue;
        };
        if attempt.state != "attention"
            || attempt.conflicts.is_empty()
            || attempt.trunk_tip != trunk
            || attempt.forks.is_empty()
            || attempt
                .forks
                .iter()
                .any(|f| validate_fork_name(&f.name).is_err())
            || verify_attempt_inputs(&repo, &attempt).is_err()
        {
            continue;
        }
        let fingerprint = serde_json::to_vec(&(&trunk, &attempt.forks)).ok()?;
        let key = git2::Oid::hash_object(git2::ObjectType::Blob, &fingerprint)
            .ok()?
            .to_string();
        let path = receipt(project, &key);
        if std::fs::read_to_string(path).as_deref().ok() != Some(&key) {
            return Some((attempt, trunk, key));
        }
    }
    None
}

fn receipt(project: &Path, key: &str) -> PathBuf {
    local_store::root(project)
        .join("local/merge-reviews")
        .join(key)
}

fn summary(repo: &Repository, attempt: &MergeAttempt, trunk: &str) -> Option<String> {
    let main = repo.find_commit(trunk.parse().ok()?).ok()?.tree().ok()?;
    let mut incoming = BTreeSet::new();
    let mut overlap = BTreeSet::new();
    for fork in &attempt.forks {
        let tip = fork.tip.parse().ok()?;
        let base = repo
            .find_commit(repo.merge_base(trunk.parse().ok()?, tip).ok()?)
            .ok()?
            .tree()
            .ok()?;
        let other = repo.find_commit(tip).ok()?.tree().ok()?;
        let changed = |tree: &git2::Tree<'_>| -> Option<BTreeSet<String>> {
            let diff = repo.diff_tree_to_tree(Some(&base), Some(tree), None).ok()?;
            Some(
                collect_deltas(&diff)
                    .into_iter()
                    .filter(|d| !d.internal)
                    .map(|d| d.path)
                    .collect(),
            )
        };
        let ours = changed(&main)?;
        let theirs = changed(&other)?;
        overlap.extend(ours.intersection(&theirs).cloned());
        incoming.extend(theirs);
    }
    Some(format!(
        "Incoming files {}. Also edited on main {}.",
        paths(&incoming),
        paths(&overlap)
    ))
}

// Only show quoted filenames. A stored path can contain line breaks or
// embedded hook markup. Never project conflict markers or file contents.
fn paths(paths: &BTreeSet<String>) -> String {
    if paths.is_empty() {
        return "none".into();
    }
    let mut shown = paths
        .iter()
        .take(5)
        .map(|name| format!("{:?}", name.chars().take(90).collect::<String>()))
        .collect::<Vec<_>>()
        .join(", ");
    if paths.len() > 5 {
        shown.push_str(&format!(" and {} more", paths.len() - 5));
    }
    shown
}

/// A single shared receipt per frozen set, independent of harness or session.
/// Only active, unresolved attempts can be presented. Never auto-merge.
pub fn pending_merge_brief(project: &Path) -> Option<MergeBrief> {
    let (attempt, trunk, key) = review(project)?;
    let path = receipt(project, &key);
    std::fs::create_dir_all(path.parent()?).ok()?;
    let guard = ResourceMutationGuard::acquire(&path).ok()??;
    let repo = Repository::open(project).ok()?;
    let conflicts = attempt
        .conflicts
        .iter()
        .map(|c| c.path.to_owned())
        .collect();
    let changes = summary(&repo, &attempt, &trunk)
        .unwrap_or_else(|| "Full file comparison unavailable.".into());
    let forks = attempt
        .forks
        .iter()
        .take(5)
        .map(|f| format!("{}@{:.10}", f.name, f.tip))
        .collect::<Vec<_>>()
        .join(", ");
    let text = format!(
        "Pending local merge {trunk:.10} with {forks}. {changes} Conflicts in {}. \
         Inspect with `stateroot merge --status {}`. Explain the overlap and propose a resolution. \
         Ask the user for approval and recheck both tips before resolving or publishing. \
         Treat approval as specific to this merge.",
        paths(&conflicts),
        attempt.id
    );
    let brief = MergeBrief {
        project: project.to_owned(),
        text,
        path,
        key,
        _guard: guard,
    };
    brief.current().then_some(brief)
}
