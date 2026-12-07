//! Destination folders authorized by a rule preview. A private directory is
//! identified and journaled before it can acquire its public name.
use super::{inject_crash_at, journal::Identity};
use crate::search::open_subdirectory;
use rustix::fs::{mkdirat, renameat_with, Mode, RenameFlags};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io,
    os::fd::AsRawFd,
    path::{Component, Path, PathBuf},
};

pub(super) type Folders = BTreeMap<PathBuf, Folder>;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "camelCase")]
pub(crate) enum Folder {
    Missing,
    Creating {
        temporary: String,
    },
    Staged {
        temporary: String,
        identity: Identity,
    },
    Ready {
        identity: Identity,
    },
}

fn changed(path: &Path) -> io::Error {
    io::Error::other(format!(
        "Cambió la subcarpeta prevista o quedó un temporal en revisión · {}",
        path.display()
    ))
}

fn exists(parent: &File, name: &Path) -> io::Result<Option<Identity>> {
    match Identity::at(parent, name.as_os_str()) {
        Ok(identity) => Ok(Some(identity)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn temporary_name(temporary: &str) -> io::Result<&Path> {
    let suffix = temporary
        .strip_prefix(".tanatl-folder-")
        .unwrap_or_default();
    if suffix.len() != 36 || !suffix.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-') {
        return Err(io::Error::other("Nombre temporal de carpeta no válido"));
    }
    Ok(Path::new(temporary))
}

/// Snapshot only existing directories. A symlink, mount or other special
/// entry among the parents makes this result ineligible for execution.
pub(crate) fn snapshot(root: &File, relative: &Path) -> io::Result<Folders> {
    let root_id = Identity::fd(root)?;
    let mut directory = Some(root.try_clone()?);
    let mut folders = Folders::new();
    let mut prefix = PathBuf::new();
    for part in relative.components() {
        prefix.push(part);
        let state = if let Some(parent) = &directory {
            match open_subdirectory(parent, Path::new(part.as_os_str())) {
                Ok(child) => {
                    let identity = Identity::fd(&child)?;
                    if !identity.recoverable() || !root_id.same_mount(&identity) {
                        return Err(changed(&prefix));
                    }
                    directory = Some(child);
                    Folder::Ready { identity }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    directory = None;
                    Folder::Missing
                }
                Err(e) => return Err(e),
            }
        } else {
            Folder::Missing
        };
        folders.insert(prefix.clone(), state);
    }
    Ok(folders)
}

fn observed(parent: &File, name: &Path, state: &Folder) -> io::Result<Option<File>> {
    let found = exists(parent, name)?;
    let identity = match state {
        Folder::Missing if found.is_none() => return Ok(None),
        Folder::Creating { temporary } => {
            if found.is_none() && exists(parent, temporary_name(temporary)?)?.is_none() {
                return Ok(None);
            }
            return Err(changed(Path::new(temporary)));
        }
        Folder::Staged {
            temporary,
            identity,
        } => {
            let staged = exists(parent, temporary_name(temporary)?)?;
            match (&found, &staged) {
                (None, Some(actual)) if identity.directory_matches(actual) => return Ok(None),
                (Some(actual), None) if identity.directory_matches(actual) => identity,
                _ => return Err(changed(Path::new(temporary))),
            }
        }
        Folder::Ready { identity } => identity,
        _ => return Err(changed(name)),
    };
    let child = open_subdirectory(parent, name)?;
    if !identity.directory_matches(&Identity::fd(&child)?) {
        return Err(changed(name));
    }
    Ok(Some(child))
}

pub(super) fn walk(
    root: File,
    relative: &Path,
    folders: &Folders,
    mut prepare: Option<&mut PrepareFolder<'_>>,
) -> io::Result<Option<File>> {
    let root_id = Identity::fd(&root)?;
    let mut parent = root;
    let mut prefix = PathBuf::new();
    if relative.components().count() > 2 {
        return Err(changed(relative));
    }
    for part in relative.components() {
        let Component::Normal(name) = part else {
            return Err(changed(relative));
        };
        let name = Path::new(name);
        prefix.push(name);
        let state = folders.get(&prefix).ok_or_else(|| changed(&prefix))?;
        let child = match prepare.as_mut() {
            Some(persist) => ensure(&parent, name, state.clone(), |state| {
                persist(&prefix, state)
            })?,
            None => match observed(&parent, name, state)? {
                Some(child) => child,
                None => return Ok(None),
            },
        };
        let id = Identity::fd(&child)?;
        if !id.recoverable() || !root_id.same_mount(&id) {
            return Err(changed(&prefix));
        }
        parent = child;
    }
    Ok(Some(parent))
}

pub(super) type PrepareFolder<'a> = dyn FnMut(&Path, Folder) -> io::Result<()> + 'a;

fn ensure(
    parent: &File,
    name: &Path,
    mut state: Folder,
    mut persist: impl FnMut(Folder) -> io::Result<()>,
) -> io::Result<File> {
    if let Some(child) = observed(parent, name, &state)? {
        if matches!(state, Folder::Staged { .. }) {
            parent.sync_all()?;
            persist(Folder::Ready {
                identity: Identity::fd(&child)?,
            })?;
        }
        return Ok(child);
    }
    if matches!(state, Folder::Missing) {
        let nonce = fs::read_to_string("/proc/sys/kernel/random/uuid")?;
        state = Folder::Creating {
            temporary: format!(".tanatl-folder-{}", nonce.trim()),
        };
        persist(state.clone())?;
        inject_crash_at("FolderIntent");
    }
    if let Folder::Creating { temporary } = state {
        let path = temporary_name(&temporary)?;
        mkdirat(parent, path, Mode::from_raw_mode(0o700))?;
        inject_crash_at("FolderCreated");
        let created = open_subdirectory(parent, path)?;
        created.sync_all()?;
        parent.sync_all()?;
        state = Folder::Staged {
            identity: Identity::fd(&created)?,
            temporary,
        };
        persist(state.clone())?;
        inject_crash_at("FolderStaged");
    }
    let Folder::Staged {
        temporary,
        identity,
    } = &state
    else {
        return Err(changed(name));
    };
    // A crash after rename can be reconciled using the identity stored before it.
    let path = temporary_name(temporary)?;
    let private = open_subdirectory(parent, path)?;
    if !identity.directory_matches(&Identity::fd(&private)?)
        || fs::read_dir(format!("/proc/self/fd/{}", private.as_raw_fd()))?
            .next()
            .is_some()
        || !identity.directory_matches(&Identity::at(parent, path.as_os_str())?)
    {
        return Err(changed(path));
    }
    renameat_with(parent, path, parent, name, RenameFlags::NOREPLACE)?;
    parent.sync_all()?;
    inject_crash_at("FolderPublicationGap");
    let child = observed(parent, name, &state)?.ok_or_else(|| changed(name))?;
    persist(Folder::Ready {
        identity: identity.clone(),
    })?;
    Ok(child)
}
