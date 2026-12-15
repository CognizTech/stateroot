//! File publication for an explicit restore over an existing checkpoint. Capture the actual
//! file before checking its saved contents, then install into the vacant path
//! without replacing anything an editor subsequently writes there.

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf};

use git2::{ObjectType, Oid, Repository, Tree};

use super::{format::invalid, ExchangeError};
use crate::local_store;

#[derive(Clone, Copy)]
struct FileVersion {
    oid: Oid,
    mode: i32,
}

impl FileVersion {
    fn at(tree: &Tree<'_>, path: &Path) -> Result<Option<Self>, ExchangeError> {
        match tree.get_path(path) {
            Ok(entry)
                if entry.kind() == Some(ObjectType::Blob)
                    && matches!(entry.filemode(), 0o100644 | 0o100755) =>
            {
                Ok(Some(Self {
                    oid: entry.id(),
                    mode: entry.filemode(),
                }))
            }
            Ok(_) => Err(ExchangeError::Refused(format!(
                "exchange checkout requires an ordinary file at {}",
                path.display()
            ))),
            Err(error) if error.code() == git2::ErrorCode::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn matches(
        self,
        path: &Path,
        permissions: Option<&fs::Permissions>,
    ) -> Result<bool, ExchangeError> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_file() => metadata,
            Ok(_) => return Ok(false),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        if permissions.is_some_and(|expected| {
            !crate::safe_io::same_file_permissions(&metadata.permissions(), expected)
        }) {
            return Ok(false);
        }
        let bytes = fs::read(path)?;
        Ok(bytes.len() as u64 == metadata.len()
            && Oid::hash_object(ObjectType::Blob, &bytes)? == self.oid)
    }
}

struct Edit {
    path: PathBuf,
    before: Option<FileVersion>,
    after: Option<FileVersion>,
    before_permissions: Option<fs::Permissions>,
    after_permissions: Option<fs::Permissions>,
    captured: bool,
    installed: bool,
}

pub(super) struct ExistingCheckout {
    recovery: PathBuf,
    edits: Vec<Edit>,
    created_directories: Vec<PathBuf>,
}

impl ExistingCheckout {
    pub(super) fn new(project: &Path) -> Result<Self, ExchangeError> {
        let local = local_store::root(project).join("local");
        // A normal initialized checkout already has this directory for the
        // lineage lock. Require its ordinary, checkout-relative location.
        for directory in [local_store::root(project), local.clone()] {
            if !fs::symlink_metadata(directory)?.is_dir() {
                return Err(invalid(
                    "exchange checkout requires a local recovery directory",
                ));
            }
        }
        let recovery = tempfile::Builder::new()
            .prefix("exchange-recovery-")
            .tempdir_in(local)?
            .keep();
        Ok(Self {
            recovery,
            edits: Vec::new(),
            created_directories: Vec::new(),
        })
    }

    fn ensure_parent(&mut self, project: &Path, path: &Path) -> Result<(), ExchangeError> {
        let portable = path
            .to_str()
            .is_some_and(|path| !path.contains(['\\', ':']));
        if !portable
            || !path
                .components()
                .all(|item| matches!(item, Component::Normal(_)))
        {
            return Err(invalid("invalid exchange checkout path"));
        }
        let mut directory = project.to_path_buf();
        for component in path.parent().into_iter().flat_map(Path::components) {
            directory.push(component);
            match fs::symlink_metadata(&directory) {
                Ok(metadata) if metadata.is_dir() => {}
                Ok(_) => return Err(conflict(path)),
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    match fs::create_dir(&directory) {
                        Ok(()) => self.created_directories.push(directory.clone()),
                        Err(error)
                            if error.kind() == ErrorKind::AlreadyExists
                                && fs::symlink_metadata(&directory)?.is_dir() => {}
                        Err(error) => return Err(error.into()),
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    fn check_parent(project: &Path, path: &Path) -> Result<(), ExchangeError> {
        let mut directory = project.to_path_buf();
        for component in path.parent().into_iter().flat_map(Path::components) {
            directory.push(component);
            if !fs::symlink_metadata(&directory)
                .map_err(|error| work_collision(path, error))?
                .is_dir()
            {
                return Err(conflict(path));
            }
        }
        Ok(())
    }

    pub(super) fn apply(
        &mut self,
        repo: &Repository,
        project: &Path,
        before: Oid,
        selected: Oid,
        paths: &[PathBuf],
    ) -> Result<(), ExchangeError> {
        let before = repo.find_tree(before)?;
        let after = repo.find_commit(selected)?.tree()?;
        for path in paths {
            self.ensure_parent(project, path)?;
            let live = project.join(path);
            let old = FileVersion::at(&before, path)?;
            let new = FileVersion::at(&after, path)?;
            // Imports may have already published these immutable sidecars.
            // The next tree then adds their existing bytes to its lineage.
            if path.starts_with(".stateroot/roots") || path.starts_with(".stateroot/transitions") {
                if let Some(version) = new {
                    if version.matches(&live, None)? {
                        self.edits.push(Edit {
                            path: path.clone(),
                            before: None,
                            after: Some(version),
                            before_permissions: None,
                            after_permissions: None,
                            captured: false,
                            installed: false,
                        });
                        continue;
                    }
                }
            }
            let before_permissions = old
                .map(|_| {
                    let metadata =
                        fs::symlink_metadata(&live).map_err(|error| work_collision(path, error))?;
                    if !metadata.is_file() {
                        return Err(conflict(path));
                    }
                    Ok(metadata.permissions())
                })
                .transpose()?;
            let next = new.map(|version| self.stage(repo, version)).transpose()?;
            let original = self.recovery.join("original").join(path);
            if old.is_some() {
                fs::create_dir_all(original.parent().expect("recovery file parent"))?;
            }
            self.edits.push(Edit {
                path: path.clone(),
                before: old,
                after: new,
                before_permissions,
                after_permissions: None,
                captured: false,
                installed: false,
            });
            let edit = self.edits.last_mut().expect("recorded edit");
            #[cfg(test)]
            super::destination::run_before_existing_write(project, path);
            Self::check_parent(project, path)?;
            if let Some(old) = old {
                if !fs::symlink_metadata(&live)
                    .map_err(|error| work_collision(path, error))?
                    .is_file()
                {
                    return Err(conflict(path));
                }
                if let Err(error) = fs::rename(&live, &original) {
                    return Err(work_collision(path, error));
                }
                edit.captured = true;
                if !old.matches(&original, edit.before_permissions.as_ref())? {
                    tracing::debug!(path = %path.display(), "captured file differs from the saved checkpoint");
                    return Err(conflict(path));
                }
            }
            if let Some(next) = next {
                if let (Some(old), Some(new)) = (old, new) {
                    inherit_permissions(next.as_file(), &original, path, old, new)?;
                }
                edit.after_permissions = Some(next.as_file().metadata()?.permissions());
                Self::check_parent(project, path)?;
                next.persist_noclobber(&live)
                    .map_err(|error| {
                        tracing::debug!(path = %path.display(), error = %error.error, "could not publish the downloaded file exclusively");
                        work_collision(path, error.error)
                    })?;
                edit.installed = true;
            }
        }
        Ok(())
    }

    fn stage(
        &self,
        repo: &Repository,
        version: FileVersion,
    ) -> Result<tempfile::NamedTempFile, ExchangeError> {
        let builder = tempfile::Builder::new();
        #[cfg(unix)]
        let builder = {
            use std::os::unix::fs::PermissionsExt;
            let mut builder = builder;
            let mode = if version.mode == 0o100755 {
                0o777
            } else {
                0o666
            };
            builder.permissions(fs::Permissions::from_mode(mode));
            builder
        };
        let mut file = builder.tempfile_in(&self.recovery)?;
        file.write_all(repo.find_blob(version.oid)?.content())?;
        file.as_file().sync_all()?;
        Ok(file)
    }

    pub(super) fn verify(&self, project: &Path) -> Result<(), ExchangeError> {
        for edit in &self.edits {
            let live = project.join(&edit.path);
            let matches = match edit.after {
                Some(version) => version.matches(&live, edit.after_permissions.as_ref())?,
                None => {
                    matches!(fs::symlink_metadata(&live), Err(error) if error.kind() == ErrorKind::NotFound)
                }
            };
            if !matches {
                return Err(conflict(&edit.path));
            }
            // An editor holding the old inode can still write it after the
            // rename. Preserve such bytes if that write has arrived by here.
            if let Some(before) = edit.before.filter(|_| edit.captured) {
                if !before.matches(
                    &self.recovery.join("original").join(&edit.path),
                    edit.before_permissions.as_ref(),
                )? {
                    return Err(conflict(&edit.path));
                }
            }
        }
        Ok(())
    }

    pub(super) fn rollback(self, project: &Path) -> Result<(), ExchangeError> {
        let mut issue = None;
        for edit in self.edits.iter().rev() {
            if let Err(error) = self.restore_edit(project, edit) {
                issue.get_or_insert(error);
            }
        }
        for directory in self.created_directories.iter().rev() {
            // Only remove directories we made, and only while they are empty.
            let _ = fs::remove_dir(directory);
        }
        if let Some(issue) = issue {
            return Err(self.recovery_error(&issue));
        }
        self.finish();
        Ok(())
    }

    fn restore_edit(&self, project: &Path, edit: &Edit) -> Result<(), ExchangeError> {
        if !edit.installed && !edit.captured {
            return Ok(());
        }
        Self::check_parent(project, &edit.path)?;
        let live = project.join(&edit.path);
        if edit.installed {
            let expected = edit.after.expect("installed checkout file");
            if !expected.matches(&live, edit.after_permissions.as_ref())? {
                return Err(conflict(&edit.path));
            }
            let displaced = self.recovery.join("displaced").join(&edit.path);
            fs::create_dir_all(displaced.parent().expect("recovery file parent"))?;
            fs::rename(&live, &displaced).map_err(|error| work_collision(&edit.path, error))?;
            if !expected.matches(&displaced, edit.after_permissions.as_ref())? {
                // A write raced the rollback too. Put it back when the path
                // is still vacant, and keep the original recovery bytes.
                if fs::symlink_metadata(&displaced)?.is_file() {
                    fs::hard_link(displaced, live)
                        .map_err(|error| work_collision(&edit.path, error))?;
                }
                return Err(conflict(&edit.path));
            }
        }
        if edit.captured {
            let original = self.recovery.join("original").join(&edit.path);
            // A collision with a later save leaves that save at its live
            // path and the original under the recovery directory.
            if !fs::symlink_metadata(&original)?.is_file() {
                return Err(conflict(&edit.path));
            }
            fs::hard_link(original, live).map_err(|error| work_collision(&edit.path, error))?;
        }
        Ok(())
    }

    pub(super) fn recovery_error(&self, issue: &ExchangeError) -> ExchangeError {
        ExchangeError::Refused(format!(
            "exchange restore stopped, recovery files are at {} ({issue}); close any editor handles before inspecting the recovery files",
            self.recovery.display()
        ))
    }

    pub(super) fn finish(self) {
        if let Err(error) = fs::remove_dir_all(&self.recovery) {
            tracing::warn!(
                %error,
                path = %self.recovery.display(),
                "exchange checkout recovery directory could not be cleaned"
            );
        }
    }
}

fn inherit_permissions(
    next: &fs::File,
    original: &Path,
    path: &Path,
    before: FileVersion,
    after: FileVersion,
) -> Result<(), ExchangeError> {
    let permissions = fs::metadata(original)?.permissions();
    #[cfg(unix)]
    let permissions = {
        use std::os::unix::fs::PermissionsExt;
        let mut mode = permissions.mode();
        if mode & 0o7000 != 0 {
            return Err(conflict(path));
        }
        if before.mode != after.mode {
            mode = if after.mode == 0o100755 {
                mode | ((mode & 0o444) >> 2)
            } else {
                mode & !0o111
            };
        }
        fs::Permissions::from_mode(mode)
    };
    #[cfg(not(unix))]
    let _ = (path, before.mode, after.mode);
    next.set_permissions(permissions)?;
    next.sync_all()?;
    Ok(())
}

fn conflict(path: &Path) -> ExchangeError {
    ExchangeError::Refused(format!("destination work conflicts at {}", path.display()))
}

fn work_collision(path: &Path, error: std::io::Error) -> ExchangeError {
    if matches!(error.kind(), ErrorKind::AlreadyExists | ErrorKind::NotFound) {
        conflict(path)
    } else {
        error.into()
    }
}
