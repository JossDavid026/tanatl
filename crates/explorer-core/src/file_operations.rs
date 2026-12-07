//! Linux filesystem transfers. Private staging hides incomplete copies; descriptor
//! anchored walks never follow a source symlink. Verification is conservative:
//! unsupported metadata or a changing source stops retirement of the original.
use super::duplicate_name;
use crate::ExplorerCore;
use rustix::fs::{AtFlags, OFlags, RenameFlags};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fs::{self, File, FileTimes, Metadata, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};

#[derive(Debug)]
struct Snapshot {
    metadata: Metadata,
    mount: u64,
    attributes: BTreeMap<OsString, Vec<u8>>,
    kind: Kind,
}
#[derive(Debug, PartialEq)]
enum Kind {
    File([u8; 32]),
    Link(PathBuf),
    Directory(BTreeMap<OsString, Snapshot>),
}
impl PartialEq for Snapshot {
    fn eq(&self, other: &Self) -> bool {
        same_metadata(&self.metadata, &other.metadata, true)
            && self.mount == other.mount
            && self.attributes == other.attributes
            && self.kind == other.kind
    }
}

fn changed() -> io::Error {
    io::Error::other("Los datos cambiaron durante la operación; se conservó su contenido")
}
fn same_identity(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino() && a.file_type() == b.file_type()
}
fn same_metadata(a: &Metadata, b: &Metadata, identity: bool) -> bool {
    a.uid() == b.uid() && a.gid() == b.gid() && same_metadata_except_owner(a, b, identity)
}
fn same_metadata_except_owner(a: &Metadata, b: &Metadata, identity: bool) -> bool {
    (!identity
        || (same_identity(a, b) && a.ctime() == b.ctime() && a.ctime_nsec() == b.ctime_nsec()))
        && a.mode() == b.mode()
        && a.mtime() == b.mtime()
        && a.mtime_nsec() == b.mtime_nsec()
        && (!a.is_file() || a.len() == b.len())
}
fn directory(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC).bits() as i32)
        .open(path)
}
fn anchored(file: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}
fn child_names(directory: &Path) -> io::Result<Vec<OsString>> {
    let mut names = fs::read_dir(directory)?
        .map(|entry| entry.map(|e| e.file_name()))
        .collect::<io::Result<Vec<_>>>()?;
    names.sort();
    Ok(names)
}
fn attributes(path: &Path) -> io::Result<BTreeMap<OsString, Vec<u8>>> {
    use std::os::unix::ffi::OsStrExt;
    // Linux limits xattr names and individual values to 64 KiB. An unsupported
    // filesystem has no attributes to preserve; other errors are not discarded.
    let mut names = vec![0u8; 65536];
    let length = match rustix::fs::llistxattr(path, names.as_mut_slice()) {
        Ok(length) => length,
        Err(rustix::io::Errno::NOTSUP) => return Ok(BTreeMap::new()),
        Err(error) => return Err(error.into()),
    };
    let mut result = BTreeMap::new();
    for name in names[..length]
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
    {
        let name = OsStr::from_bytes(name);
        let mut value = vec![0u8; 65536];
        let length = rustix::fs::lgetxattr(path, name, value.as_mut_slice())?;
        value.truncate(length);
        result.insert(name.to_owned(), value);
    }
    Ok(result)
}
// A normal copy creates files for the receiving user and may target a remote
// filesystem without POSIX metadata support. Move requires exact preservation
// before it may retire the source; copy reports any resulting metadata drift.
fn metadata_result(result: io::Result<()>, strict: bool) -> io::Result<()> {
    if strict {
        result
    } else {
        Ok(())
    }
}
fn preserve_metadata(path: &Path, snapshot: &Snapshot, strict_metadata: bool) -> io::Result<()> {
    let metadata = &snapshot.metadata;
    if strict_metadata {
        rustix::fs::chownat(
            rustix::fs::CWD,
            path,
            Some(rustix::process::Uid::from_raw(metadata.uid())),
            Some(rustix::process::Gid::from_raw(metadata.gid())),
            AtFlags::SYMLINK_NOFOLLOW,
        )?;
    }
    if !metadata.file_type().is_symlink() {
        metadata_result(
            fs::set_permissions(path, metadata.permissions()),
            strict_metadata,
        )?;
    }
    for (name, value) in &snapshot.attributes {
        metadata_result(
            rustix::fs::lsetxattr(
                path,
                name.as_os_str(),
                value,
                rustix::fs::XattrFlags::empty(),
            )
            .map_err(Into::into),
            strict_metadata,
        )?;
    }
    if metadata.file_type().is_symlink() {
        metadata_result(
            rustix::fs::utimensat(
                rustix::fs::CWD,
                path,
                &rustix::fs::Timestamps {
                    last_access: rustix::fs::Timespec {
                        tv_sec: metadata.atime(),
                        tv_nsec: metadata.atime_nsec(),
                    },
                    last_modification: rustix::fs::Timespec {
                        tv_sec: metadata.mtime(),
                        tv_nsec: metadata.mtime_nsec(),
                    },
                },
                AtFlags::SYMLINK_NOFOLLOW,
            )
            .map_err(Into::into),
            strict_metadata,
        )?;
    } else {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(OFlags::NOFOLLOW.bits() as i32)
            .open(path)?;
        metadata_result(
            file.set_times(
                FileTimes::new()
                    .set_accessed(metadata.accessed()?)
                    .set_modified(metadata.modified()?),
            ),
            strict_metadata,
        )?;
        file.sync_all()?;
    }
    Ok(())
}

/// Capture/copy one tree without following symlinks or traversing mount points.
/// Pinned directory descriptors survive ancestor replacement during a walk.
fn mount_id(path: &Path) -> io::Result<u64> {
    let stat = rustix::fs::statx(
        rustix::fs::CWD,
        path,
        AtFlags::SYMLINK_NOFOLLOW,
        rustix::fs::StatxFlags::MNT_ID,
    )?;
    if stat.stx_mask & rustix::fs::StatxFlags::MNT_ID.bits() == 0 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "No se pudo identificar el sistema de archivos",
        ));
    }
    Ok(stat.stx_mnt_id)
}
fn capture(
    path: &Path,
    device: u64,
    destination: Option<&Path>,
    depth: usize,
) -> io::Result<Snapshot> {
    capture_with_policy(path, device, destination, depth, true)
}
fn capture_with_policy(
    path: &Path,
    device: u64,
    destination: Option<&Path>,
    depth: usize,
    strict_metadata: bool,
) -> io::Result<Snapshot> {
    capture_inner(
        path,
        device,
        mount_id(path)?,
        destination,
        depth,
        &mut BTreeMap::new(),
        strict_metadata,
        &mut |_, _| Ok(()),
        None,
    )
}

type ProgressCallback<'a> = dyn FnMut(u64, &Path) -> io::Result<()> + 'a;

fn capture_controlled(
    path: &Path,
    device: u64,
    destination: Option<&Path>,
    strict_metadata: bool,
    progress: &mut ProgressCallback<'_>,
) -> io::Result<Snapshot> {
    capture_inner(
        path,
        device,
        mount_id(path)?,
        destination,
        0,
        &mut BTreeMap::new(),
        strict_metadata,
        progress,
        None,
    )
}
#[allow(clippy::too_many_arguments)]
fn capture_inner(
    path: &Path,
    device: u64,
    mount: u64,
    destination: Option<&Path>,
    depth: usize,
    hardlinks: &mut BTreeMap<(u64, u64), PathBuf>,
    strict_metadata: bool,
    progress: &mut ProgressCallback<'_>,
    retained_output: Option<&mut Option<File>>,
) -> io::Result<Snapshot> {
    progress(0, path)?;
    if depth > 256 {
        return Err(io::Error::other(
            "La carpeta supera el límite de profundidad",
        ));
    }
    let before = fs::symlink_metadata(path)?;
    if before.dev() != device || mount_id(path)? != mount {
        return Err(io::Error::other(
            "No se pueden transferir montajes anidados dentro de una carpeta",
        ));
    }
    let attrs = attributes(path)?;
    let kind = if before.file_type().is_symlink() {
        let target = fs::read_link(path)?;
        if let Some(destination) = destination {
            std::os::unix::fs::symlink(&target, destination)?;
        }
        Kind::Link(target)
    } else if before.is_dir() {
        let source_dir = directory(path)?;
        if !same_identity(&before, &source_dir.metadata()?) {
            return Err(changed());
        }
        let source_path = anchored(&source_dir);
        let names = child_names(&source_path)?;
        if let Some(destination) = destination {
            fs::DirBuilder::new().mode(0o700).create(destination)?;
        }
        let mut children = BTreeMap::new();
        for name in &names {
            let target = destination.map(|destination| destination.join(name));
            children.insert(
                name.clone(),
                capture_inner(
                    &source_path.join(name),
                    device,
                    mount,
                    target.as_deref(),
                    depth + 1,
                    hardlinks,
                    strict_metadata,
                    progress,
                    None,
                )?,
            );
        }
        if names != child_names(&source_path)?
            || !same_metadata(&before, &source_dir.metadata()?, true)
        {
            return Err(changed());
        }
        Kind::Directory(children)
    } else if before.is_file() {
        // NONBLOCK prevents a raced replacement with a FIFO from hanging a worker.
        let mut source = OpenOptions::new()
            .read(true)
            .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
            .open(path)?;
        if !same_metadata(&before, &source.metadata()?, true) {
            return Err(changed());
        }
        let previous_link = hardlinks.get(&(before.dev(), before.ino())).cloned();
        let mut output = match destination {
            Some(destination) => {
                let linked = match previous_link {
                    Some(previous) => match fs::hard_link(previous, destination) {
                        Ok(()) => true,
                        Err(error)
                            if !strict_metadata
                                && matches!(
                                    error.kind(),
                                    io::ErrorKind::Unsupported | io::ErrorKind::PermissionDenied
                                ) =>
                        {
                            false
                        }
                        Err(error) => return Err(error),
                    },
                    None => false,
                };
                if linked {
                    None
                } else {
                    hardlinks.insert((before.dev(), before.ino()), destination.to_path_buf());
                    Some(
                        OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .mode(0o600)
                            .open(destination)?,
                    )
                }
            }
            None => None,
        };
        if let (Some(pin), Some(fd)) = (retained_output, output.as_ref()) {
            *pin = Some(fd.try_clone()?);
        }
        let mut hash = Sha256::new();
        let mut buffer = vec![0u8; 128 * 1024];
        loop {
            let length = source.read(&mut buffer)?;
            if length == 0 {
                break;
            }
            progress(
                if destination.is_some() {
                    length as u64
                } else {
                    0
                },
                path,
            )?;
            hash.update(&buffer[..length]);
            if let Some(output) = output.as_mut() {
                output.write_all(&buffer[..length])?;
            }
        }
        if !same_metadata(&before, &source.metadata()?, true) {
            return Err(changed());
        }
        if let Some(output) = output {
            output.sync_all()?;
        }
        Kind::File(hash.finalize().into())
    } else {
        return Err(io::Error::new(io::ErrorKind::Unsupported,
            "Solo se pueden transferir o eliminar permanentemente archivos normales, carpetas y enlaces simbólicos"));
    };
    if !same_metadata(&before, &fs::symlink_metadata(path)?, true) || attrs != attributes(path)? {
        return Err(changed());
    }
    let snapshot = Snapshot {
        metadata: before,
        mount,
        attributes: attrs,
        kind,
    };
    if let Some(destination) = destination {
        preserve_metadata(destination, &snapshot, strict_metadata)?;
    }
    Ok(snapshot)
}

#[cfg(test)]
fn verify_copy(expected: &Snapshot, actual: &Snapshot) -> io::Result<()> {
    verify_copy_with_policy(expected, actual, true)
}
fn verify_copy_with_policy(
    expected: &Snapshot,
    actual: &Snapshot,
    strict_metadata: bool,
) -> io::Result<()> {
    if strict_metadata
        && (!same_metadata(&expected.metadata, &actual.metadata, false)
            || expected.attributes != actual.attributes)
    {
        return Err(io::Error::other(
            "No se verificaron los metadatos de la copia; se conservó el origen",
        ));
    }
    match (&expected.kind, &actual.kind) {
        (Kind::Directory(a), Kind::Directory(b)) if a.keys().eq(b.keys()) => {
            for name in a.keys() {
                verify_copy_with_policy(&a[name], &b[name], strict_metadata)?;
            }
        }
        (Kind::File(a), Kind::File(b)) if a == b => (),
        (Kind::Link(a), Kind::Link(b)) if a == b => (),
        _ => {
            return Err(io::Error::other(
                "El contenido de la copia no se verificó; se conservó el origen",
            ))
        }
    }
    Ok(())
}
fn metadata_copied_exactly(expected: &Snapshot, actual: &Snapshot) -> bool {
    same_metadata(&expected.metadata, &actual.metadata, false)
        && expected.attributes == actual.attributes
        && (!expected.metadata.is_file() || expected.metadata.nlink() == actual.metadata.nlink())
        && match (&expected.kind, &actual.kind) {
            (Kind::Directory(a), Kind::Directory(b)) => a.iter().all(|(name, child)| {
                b.get(name)
                    .is_some_and(|other| metadata_copied_exactly(child, other))
            }),
            _ => true,
        }
}
fn verify_source(expected: &Snapshot, actual: &Snapshot, renamed_root: bool) -> io::Result<()> {
    verify_source_affected(expected, actual, renamed_root, &BTreeSet::new())
}
fn verify_source_affected(
    expected: &Snapshot,
    actual: &Snapshot,
    renamed_root: bool,
    affected_inodes: &BTreeSet<(u64, u64)>,
) -> io::Result<()> {
    let ctime_changed_by_us =
        affected_inodes.contains(&(expected.metadata.dev(), expected.metadata.ino()));
    if !same_identity(&expected.metadata, &actual.metadata)
        || expected.mount != actual.mount
        || !same_metadata(
            &expected.metadata,
            &actual.metadata,
            !renamed_root && !ctime_changed_by_us,
        )
        || expected.attributes != actual.attributes
    {
        return Err(changed());
    }
    match (&expected.kind, &actual.kind) {
        (Kind::Directory(a), Kind::Directory(b)) if a.keys().eq(b.keys()) => {
            for name in a.keys() {
                verify_source_affected(&a[name], &b[name], false, affected_inodes)?;
            }
        }
        (Kind::File(a), Kind::File(b)) if a == b => (),
        (Kind::Link(a), Kind::Link(b)) if a == b => (),
        _ => return Err(changed()),
    }
    Ok(())
}

/// Roll back only a tree created inside this operation's private staging area.
/// Restore write access for copied directories which were originally read-only.
pub(super) fn cleanup_owned_tree(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_dir() {
        let dir = directory(path)?;
        if metadata.mode() & 0o700 != 0o700 {
            dir.set_permissions(fs::Permissions::from_mode(metadata.mode() | 0o700))?;
        }
        for name in child_names(&anchored(&dir))? {
            cleanup_owned_tree(&anchored(&dir).join(name))?;
        }
        fs::remove_dir(path)
    } else {
        fs::remove_file(path)
    }
}

fn publish(
    staged: &Path,
    parent: &File,
    original_name: &OsStr,
    is_dir: bool,
) -> io::Result<(OsString, usize)> {
    for number in 0..10_000 {
        let name = if number == 0 {
            original_name.to_owned()
        } else {
            duplicate_name(original_name, is_dir, number)
        };
        match rustix::fs::renameat_with(
            rustix::fs::CWD,
            staged,
            parent,
            &name,
            RenameFlags::NOREPLACE,
        ) {
            Ok(()) => return Ok((name, number)),
            Err(rustix::io::Errno::EXIST) => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Err(io::Error::other(
        "Hay demasiados archivos con el mismo nombre en el destino",
    ))
}

pub(super) fn copy_or_move_across(
    source: &Path,
    destination: &Path,
    moving: bool,
) -> Result<Value, String> {
    transfer_with_checkpoint(source, destination, moving, || Ok(()))
}
fn transfer_with_checkpoint(
    source: &Path,
    destination: &Path,
    moving: bool,
    checkpoint: impl FnOnce() -> io::Result<()>,
) -> Result<Value, String> {
    let source_parent = directory(
        source
            .parent()
            .ok_or("No se pudo acceder a la carpeta de origen")?,
    )
    .map_err(|e| e.to_string())?;
    let destination_parent = directory(destination).map_err(|e| e.to_string())?;
    let name = source
        .file_name()
        .ok_or("No se puede transferir la raíz de un sistema de archivos")?;
    let source_path = anchored(&source_parent).join(name);
    let destination_path = anchored(&destination_parent);
    let stage = tempfile::Builder::new()
        .prefix(".fluent-transfer-")
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .tempdir_in(&destination_path)
        .map_err(|e| e.to_string())?;
    let staged = stage.path().join("payload");
    let mut metadata_warning = false;
    let prepared = (|| -> io::Result<Snapshot> {
        let metadata = fs::symlink_metadata(&source_path)?;
        let snapshot = capture_with_policy(&source_path, metadata.dev(), Some(&staged), 0, moving)?;
        checkpoint()?;
        let copied = capture(&staged, fs::symlink_metadata(&staged)?.dev(), None, 0)?;
        verify_copy_with_policy(&snapshot, &copied, moving)?;
        metadata_warning = !metadata_copied_exactly(&snapshot, &copied);
        verify_source(
            &snapshot,
            &capture(&source_path, metadata.dev(), None, 0)?,
            false,
        )?;
        Ok(snapshot)
    })();
    let snapshot = match prepared {
        Ok(snapshot) => snapshot,
        Err(error) => {
            if fs::symlink_metadata(&staged).is_ok() {
                if let Err(cleanup) = cleanup_owned_tree(&staged) {
                    let retained = stage.keep();
                    return Err(format!("La transferencia falló: {error}; se conservó el origen. La copia parcial está en {}: {cleanup}", destination.join(retained.file_name().unwrap()).display()));
                }
            }
            return Err(format!(
                "La transferencia falló; se conservó el origen: {error}"
            ));
        }
    };
    let published_result = publish(
        &staged,
        &destination_parent,
        name,
        snapshot.metadata.is_dir(),
    );
    let (published_name, number) = match published_result {
        Ok(result) => result,
        Err(error) => {
            if let Err(cleanup) = cleanup_owned_tree(&staged) {
                let retained = stage.keep();
                return Err(format!("No se pudo publicar la copia: {error}; se conservó el origen. La copia parcial está en {}: {cleanup}", destination.join(retained.file_name().unwrap()).display()));
            }
            return Err(format!(
                "No se pudo publicar la copia; se conservó el origen: {error}"
            ));
        }
    };
    let published = destination.join(&published_name);
    // A durable destination (including its directory entry) precedes retirement.
    destination_parent.sync_all().map_err(|e| {
        format!(
            "La copia está en {}; se conservó el origen porque no se pudo sincronizar la carpeta: {e}",
            published.display()
        )
    })?;
    if moving {
        retire_source(
            &source_path,
            &source_parent,
            source,
            &snapshot,
            &published,
            |_| Ok(()),
            |_| {
                let m = fs::symlink_metadata(anchored(&destination_parent).join(&published_name))?;
                let actual = capture(
                    &anchored(&destination_parent).join(&published_name),
                    m.dev(),
                    None,
                    0,
                )?;
                verify_copy_with_policy(&snapshot, &actual, true)
            },
        )?;
    }
    let mut result = if number == 0 {
        json!({"ok":1,"action":if moving {"moved"} else {"copied"}})
    } else {
        json!({"ok":1,"action":"kept_both","newName":published_name.to_string_lossy()})
    };
    if !moving && metadata_warning {
        result["metadataWarnings"] = json!(["El contenido de la copia se verificó, pero el propietario, los permisos, las fechas, los atributos extendidos o los enlaces físicos del destino difieren del origen."]);
    }
    Ok(result)
}

/// The decision is tied to the complete tree shown to the user, including inode
/// identity. Reusing a stale conflict cannot authorize overwriting a new entry.
pub(crate) struct ReplacementGuard(Box<Snapshot>);

/// Compare the complete tree, including contents, links, identity and attributes.
/// Root ctime is ignored because our own rename/undo changes it.
pub(crate) fn unchanged(path: &Path, expected: &ReplacementGuard) -> io::Result<()> {
    let actual = replacement_guard(path, &mut |_, _| Ok(()))?;
    verify_source(&expected.0, &actual.0, true)
}
pub(crate) enum PublishChoice {
    New,
    KeepBoth,
    Replace(ReplacementGuard),
}
pub(crate) struct TransferFailure {
    pub message: String,
    pub published: Option<Value>,
}
impl From<String> for TransferFailure {
    fn from(message: String) -> Self {
        Self {
            message,
            published: None,
        }
    }
}
pub(crate) fn replacement_guard(
    target: &Path,
    progress: &mut ProgressCallback<'_>,
) -> io::Result<ReplacementGuard> {
    let metadata = fs::symlink_metadata(target)?;
    capture_controlled(target, metadata.dev(), None, true, progress)
        .map(|snapshot| ReplacementGuard(Box::new(snapshot)))
}

/// Copy and verify privately, then publish one complete entry. Cancellation is
/// observed throughout hashing/copying and immediately before publication.
/// `before_publish(true)` enters the commit boundary; `false` reopens cancellation
/// when a cross-device rename must fall back to private copying.
#[cfg(test)]
pub(crate) fn transfer_managed(
    source: &Path,
    destination: &Path,
    moving: bool,
    choice: PublishChoice,
    progress: &mut ProgressCallback<'_>,
    before_publish: &mut dyn FnMut(bool) -> io::Result<()>,
) -> Result<Value, TransferFailure> {
    let name = source.file_name().ok_or_else(|| {
        TransferFailure::from("No se puede transferir la raíz del sistema".to_string())
    })?;
    transfer_named(
        source,
        destination,
        name,
        moving,
        choice,
        progress,
        before_publish,
    )
}

/// Same verified transaction with an explicit destination basename (undo/restore).
pub(crate) fn transfer_named(
    source: &Path,
    destination: &Path,
    name: &std::ffi::OsStr,
    moving: bool,
    choice: PublishChoice,
    progress: &mut ProgressCallback<'_>,
    before_publish: &mut dyn FnMut(bool) -> io::Result<()>,
) -> Result<Value, TransferFailure> {
    transfer_checkpointed(
        source,
        destination,
        name,
        moving,
        choice,
        progress,
        before_publish,
        None,
        false,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn transfer_checkpointed(
    source: &Path,
    destination: &Path,
    name: &std::ffi::OsStr,
    moving: bool,
    choice: PublishChoice,
    progress: &mut ProgressCallback<'_>,
    before_publish: &mut dyn FnMut(bool) -> io::Result<()>,
    checkpoint: Option<&crate::partial_copy::Checkpoint>,
    force_staging: bool,
    mut observer: Option<&mut crate::transfers::journal::Observer<'_>>,
) -> Result<Value, TransferFailure> {
    let failure = |error: io::Error| {
        TransferFailure::from(format!(
            "No se completó la transferencia; se conservó el origen: {error}"
        ))
    };
    use crate::transfers::journal::{self, Event};
    let journaled = observer.is_some();
    macro_rules! observe {
        ($event:expr) => {
            match observer.as_deref_mut() {
                Some(f) => f($event),
                None => Ok(()),
            }
        };
    }
    let open = if journaled {
        journal::folder
    } else {
        directory
    };
    let source_parent = open(
        source
            .parent()
            .ok_or_else(|| failure(io::Error::other("Origen sin carpeta")))?,
    )
    .map_err(failure)?;
    let destination_parent = open(destination).map_err(failure)?;
    observe!(Event::Opened(&source_parent, &destination_parent)).map_err(failure)?;
    let source_name = source.file_name().ok_or_else(|| {
        TransferFailure::from("No se puede transferir la raíz del sistema".to_string())
    })?;
    let selected = anchored(&source_parent).join(source_name);
    let target = anchored(&destination_parent).join(name);
    if moving && !force_staging && !matches!(&choice, PublishChoice::Replace(_)) {
        let pinned = File::from(
            rustix::fs::openat(
                &source_parent,
                source_name,
                rustix::fs::OFlags::PATH
                    | rustix::fs::OFlags::NOFOLLOW
                    | rustix::fs::OFlags::CLOEXEC,
                rustix::fs::Mode::empty(),
            )
            .map_err(|e| failure(e.into()))?,
        );
        let metadata = pinned.metadata().map_err(failure)?;
        progress(0, source).map_err(failure)?;
        before_publish(true).map_err(failure)?;
        observe!(Event::Verified {
            source: &metadata,
            payload: None,
            digest: None,
            new_name: false
        })
        .map_err(failure)?;
        match rename_managed(
            &selected,
            &destination_parent,
            name,
            metadata.is_dir(),
            matches!(&choice, PublishChoice::KeepBoth),
        ) {
            Ok(Some(published_name)) => {
                let published_path = destination.join(&published_name);
                if !fs::symlink_metadata(anchored(&destination_parent).join(&published_name))
                    .is_ok_and(|m| same_identity(&m, &metadata))
                {
                    return Err(TransferFailure {
                        message: format!(
                            "El nombre cambió durante el movimiento. Revisa {} y {}",
                            source.display(),
                            published_path.display()
                        ),
                        published: Some(
                            json!({"source":source,"target":published_path,"action":"review"}),
                        ),
                    });
                }
                let result = json!({"ok":1,"source":source,"target":published_path,"action":"moved","sourceRetained":false});
                if let Err(error) = destination_parent
                    .sync_all()
                    .and_then(|()| source_parent.sync_all())
                {
                    return Err(TransferFailure { message:format!("El archivo ya se movió a {}, pero no se pudieron sincronizar las carpetas: {error}",published_path.display()), published:Some(result) });
                }
                observe!(Event::Published(&published_path))
                    .and_then(|_| observe!(Event::Removed))
                    .map_err(|e| TransferFailure {
                        message: e.to_string(),
                        published: Some(result.clone()),
                    })?;
                return Ok(result);
            }
            Ok(None) => before_publish(false).map_err(failure)?,
            Err(error) => return Err(failure(error)),
        }
    }
    let mut stage = ManagedStage::new(&destination_parent, ".fluent-transfer-").map_err(failure)?;
    let staged = anchored(&stage.fd).join("payload");
    observe!(Event::Stage(&stage.named, &stage.fd)).map_err(failure)?;
    let prepared = (|| -> io::Result<(Snapshot, bool)> {
        let metadata = fs::symlink_metadata(&selected)?;
        let resumed = match checkpoint {
            Some(cp) if !moving && metadata.is_file() && metadata.len() >= 8 * 1024 * 1024 => {
                cp.stage(source, destination, &staged, progress)?
            }
            _ => false,
        };
        let snapshot = if resumed {
            let snapshot = capture_controlled(&selected, metadata.dev(), None, false, progress)?;
            preserve_metadata(&staged, &snapshot, false)?;
            snapshot
        } else {
            capture_inner(
                &selected,
                metadata.dev(),
                mount_id(&selected)?,
                Some(&staged),
                0,
                &mut BTreeMap::new(),
                moving,
                progress,
                Some(&mut stage.payload),
            )?
        };
        let copied = capture_controlled(
            &staged,
            fs::symlink_metadata(&staged)?.dev(),
            None,
            true,
            &mut |bytes, path| {
                let display = path
                    .strip_prefix(anchored(&stage.fd))
                    .ok()
                    .map(|relative| stage.named.join(relative));
                progress(bytes, display.as_deref().unwrap_or(path))
            },
        )?;
        verify_copy_with_policy(&snapshot, &copied, moving)?;
        if copied.metadata.is_file() {
            if stage.payload.is_none() {
                stage.payload = Some(File::from(rustix::fs::openat(
                    &stage.fd,
                    "payload",
                    OFlags::PATH | OFlags::NOFOLLOW,
                    rustix::fs::Mode::empty(),
                )?));
            }
            if !same_metadata(
                &copied.metadata,
                &stage.payload.as_ref().unwrap().metadata()?,
                true,
            ) {
                return Err(changed());
            }
        }
        let metadata_warning = !metadata_copied_exactly(&snapshot, &copied);
        verify_source(
            &snapshot,
            &capture_controlled(&selected, metadata.dev(), None, true, progress)?,
            false,
        )?;
        progress(0, source)?;
        Ok((snapshot, metadata_warning))
    })();
    let (snapshot, metadata_warning) = match prepared {
        Ok(value) => value,
        Err(error) => return Err(cleanup_transfer_failure(stage, &staged, destination, error)),
    };
    let staged_identity = fs::symlink_metadata(&staged).map_err(failure)?;
    let digest = match &snapshot.kind {
        Kind::File(hash) => Some(*hash),
        _ => None,
    };
    observe!(Event::Verified {
        source: &snapshot.metadata,
        payload: Some(&stage.fd),
        digest,
        new_name: matches!(choice, PublishChoice::New)
    })
    .map_err(failure)?;
    stage.check().map_err(failure)?;
    let link_pinned =
        force_staging && matches!(choice, PublishChoice::New) && stage.payload.is_some();
    let mut previous = None;
    let published = match choice {
        PublishChoice::KeepBoth => before_publish(true).and_then(|()| {
            publish(
                &staged,
                &destination_parent,
                name,
                snapshot.metadata.is_dir(),
            )
            .map(|(name, _)| name)
        }),
        PublishChoice::New => before_publish(true).and_then(|()| {
            stage.check()?;
            if let Some(pin) = stage.payload.as_ref() {
                if !same_identity(&pin.metadata()?, &fs::symlink_metadata(&staged)?) {
                    return Err(changed());
                }
                if link_pinned {
                    observe!(Event::Linking)?;
                    rustix::fs::linkat(
                        rustix::fs::CWD,
                        anchored(pin),
                        &destination_parent,
                        name,
                        rustix::fs::AtFlags::SYMLINK_FOLLOW,
                    )?;
                    return Ok(name.to_owned());
                }
            }
            rustix::fs::renameat_with(
                rustix::fs::CWD,
                &staged,
                &destination_parent,
                name,
                RenameFlags::NOREPLACE,
            )
            .map(|()| name.to_owned())
            .map_err(Into::into)
        }),
        PublishChoice::Replace(expected) => {
            (|| -> io::Result<OsString> {
                if same_identity(&snapshot.metadata, &expected.0.metadata) {
                    return Err(io::Error::other("No se puede reemplazar el archivo de origen; elige conservar ambos u omitir"));
                }
                let actual =
                    capture_controlled(&target, expected.0.metadata.dev(), None, true, progress)?;
                verify_source(&expected.0, &actual, false)?;
                progress(0, source)?;
                before_publish(true)?;
                rustix::fs::renameat_with(
                    rustix::fs::CWD,
                    &staged,
                    &destination_parent,
                    name,
                    RenameFlags::EXCHANGE,
                )?;
                // A concurrent replacement in the final check/exchange gap must
                // be restored, never discarded by the staging destructor.
                let verification = capture(&staged, expected.0.metadata.dev(), None, 0)
                    .and_then(|actual| verify_source(&expected.0, &actual, true));
                if let Err(error) = verification {
                    let ours = fs::symlink_metadata(&target)?;
                    if !same_identity(&staged_identity, &ours) {
                        return Err(io::Error::other("El destino cambió durante el reemplazo"));
                    }
                    rustix::fs::renameat_with(
                        rustix::fs::CWD,
                        &staged,
                        &destination_parent,
                        name,
                        RenameFlags::EXCHANGE,
                    )?;
                    return Err(error);
                }
                previous = Some(expected);
                Ok(name.to_owned())
            })()
        }
    };
    let published_name = match published {
        Ok(name) => name,
        Err(error) => {
            if let Ok(remaining) = fs::symlink_metadata(&staged) {
                if !same_identity(&staged_identity, &remaining) {
                    let retained = stage.keep();
                    return Err(TransferFailure::from(format!("No se reemplazó el destino: {error}. Datos conservados para recuperación en {}", destination.join(retained.file_name().unwrap()).display())));
                }
            }
            return Err(cleanup_transfer_failure(stage, &staged, destination, error));
        }
    };
    let published_path = destination.join(&published_name);
    let mut result = json!({"ok":1,"source":source,"target":published_path,"action":if moving {"moved"} else {"copied"},"sourceRetained":!moving});
    let after_publish = (|| -> Result<(), String> {
        destination_parent.sync_all().map_err(|e| {
            format!("La copia existe, pero no se pudo sincronizar la carpeta de destino: {e}")
        })?;
        observe!(Event::Published(&published_path)).map_err(|e| e.to_string())?;
        if !same_identity(
            &staged_identity,
            &fs::symlink_metadata(anchored(&destination_parent).join(&published_name))
                .map_err(|e| e.to_string())?,
        ) {
            return Err(
                "El destino cambió durante la publicación. Revisa ambas ubicaciones".into(),
            );
        }
        if link_pinned && !stage.discard_payload().map_err(|e| e.to_string())? {
            return Err("Se conservó el temporal para revisar la publicación".into());
        }
        // Cancellation after publication keeps the original and records the
        // existing result so retry cannot publish this item a second time.
        progress(0, source)
            .map_err(|e| format!("La copia ya existe; se conservó el origen: {e}"))?;
        if moving {
            retire_source(
                &selected,
                &source_parent,
                source,
                &snapshot,
                &published_path,
                |path| observe!(Event::Retiring(path)),
                |retired| {
                    if force_staging && snapshot.metadata.is_file() {
                        crate::automation::writers::check_retirement(retired)?;
                    }
                    let output = anchored(&destination_parent).join(&published_name);
                    let metadata = fs::symlink_metadata(&output)?;
                    if !same_identity(&metadata, &staged_identity) {
                        return Err(changed());
                    }
                    let actual = capture(&output, metadata.dev(), None, 0)?;
                    verify_copy_with_policy(&snapshot, &actual, true)?;
                    if journaled {
                        for (fd, path) in [
                            (&source_parent, source.parent().unwrap()),
                            (&destination_parent, destination),
                        ] {
                            if !journal::Identity::fd(fd)?
                                .directory_matches(&journal::Identity::fd(&journal::folder(path)?)?)
                            {
                                return Err(changed());
                            }
                        }
                    }
                    if !same_metadata(&actual.metadata, &fs::symlink_metadata(&output)?, true) {
                        return Err(changed());
                    }
                    Ok(())
                },
            )?;
            observe!(Event::Removed).map_err(|e| e.to_string())?;
        }
        Ok(())
    })();
    if let Some(expected) = previous {
        if let Err(error) = remove_snapshot(&staged, &expected.0, true) {
            let retained = stage.keep();
            result["replacementRecovery"] = json!(destination
                .join(retained.file_name().unwrap())
                .join("payload"));
            result["metadataWarnings"] = json!([format!(
                "El destino anterior se conservó para recuperación: {error}"
            )]);
        }
    }
    if !moving && metadata_warning {
        result["metadataWarnings"] = json!(["El contenido se verificó, pero el destino no conserva todos los permisos, fechas, atributos o enlaces del origen."]);
    }
    if let Err(message) = after_publish {
        result["sourceRetained"] = json!(fs::symlink_metadata(source).is_ok());
        return Err(TransferFailure {
            message,
            published: Some(result),
        });
    }
    Ok(result)
}
fn rename_managed(
    source: &Path,
    destination: &File,
    original_name: &OsStr,
    is_dir: bool,
    keep_both: bool,
) -> io::Result<Option<OsString>> {
    for number in 0..if keep_both { 10_000 } else { 1 } {
        let name = if number == 0 {
            original_name.to_owned()
        } else {
            duplicate_name(original_name, is_dir, number)
        };
        match rustix::fs::renameat_with(
            rustix::fs::CWD,
            source,
            destination,
            &name,
            RenameFlags::NOREPLACE,
        ) {
            Ok(()) => return Ok(Some(name)),
            Err(rustix::io::Errno::XDEV) => return Ok(None),
            Err(rustix::io::Errno::EXIST) if keep_both => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Err(io::Error::other(
        "Hay demasiados archivos con el mismo nombre en el destino",
    ))
}

/// The stage descriptor stays open through publication. Never recursively remove
/// a directory by its old name: another process may have reused that name.
struct ManagedStage {
    fd: File,
    payload: Option<File>,
    named: PathBuf,
    keep: bool,
}
impl ManagedStage {
    fn new(parent: &File, prefix: &str) -> io::Result<Self> {
        let named = tempfile::Builder::new()
            .prefix(prefix)
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(anchored(parent))?
            .keep();
        let fd = directory(&named)?;
        let stage = Self {
            fd,
            named,
            keep: false,
            payload: None,
        };
        stage.check()?;
        Ok(stage)
    }
    fn check(&self) -> io::Result<()> {
        if same_identity(&self.fd.metadata()?, &fs::symlink_metadata(&self.named)?) {
            Ok(())
        } else {
            Err(changed())
        }
    }
    fn discard_payload(&self) -> io::Result<bool> {
        let Some(pin) = &self.payload else {
            return Ok(false);
        };
        let relative = anchored(&self.fd).join("payload");
        let actual = fs::symlink_metadata(relative)?;
        if !actual.is_file() || !same_identity(&pin.metadata()?, &actual) {
            return Ok(false);
        }
        rustix::fs::unlinkat(&self.fd, "payload", rustix::fs::AtFlags::empty())?;
        self.fd.sync_all()?;
        Ok(true)
    }
    fn keep(mut self) -> PathBuf {
        self.keep = true;
        self.named.clone()
    }
}
impl Drop for ManagedStage {
    fn drop(&mut self) {
        if !self.keep && self.check().is_ok() {
            let _ = fs::remove_dir(&self.named);
        }
    }
}
fn cleanup_transfer_failure(
    stage: ManagedStage,
    staged: &Path,
    destination: &Path,
    error: io::Error,
) -> TransferFailure {
    if fs::symlink_metadata(staged).is_ok() && !stage.discard_payload().unwrap_or(false) {
        let retained = stage.keep();
        return TransferFailure::from(format!(
            "Transferencia detenida: {error}. Origen conservado. Revisa la salida parcial en {}",
            destination.join(retained.file_name().unwrap()).display()
        ));
    }
    TransferFailure::from(format!(
        "No se completó la transferencia; origen conservado: {error}"
    ))
}

fn retire_source(
    source_path: &Path,
    parent: &File,
    original: &Path,
    expected: &Snapshot,
    destination: &Path,
    mut retirement_ready: impl FnMut(&Path) -> io::Result<()>,
    verify_destination: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<(), String> {
    // Keep a changed or partially removed original in an explicit recovery path;
    // never let TempDir's destructor remove source data after a cleanup failure.
    let retirement = ManagedStage::new(parent, ".fluent-retained-").map_err(|e| {
        format!(
            "La copia verificada está en {}; el origen se conservó en {}: {e}",
            destination.display(),
            original.display()
        )
    })?;
    parent
        .sync_all()
        .and_then(|()| retirement_ready(&retirement.named))
        .map_err(|e| e.to_string())?;
    let retired = anchored(&retirement.fd).join("source");
    let recovery = original
        .parent()
        .unwrap()
        .join(retirement.named.file_name().unwrap())
        .join("source");
    if let Err(error) = rustix::fs::renameat_with(
        rustix::fs::CWD,
        source_path,
        rustix::fs::CWD,
        &retired,
        RenameFlags::NOREPLACE,
    ) {
        return Err(format!(
            "La copia verificada está en {}; se conservó el origen: {error}",
            destination.display()
        ));
    }
    let retirement_directory = &retirement.named;
    #[cfg(test)]
    if std::env::var("TANATL_TEST_CRASH_AT").as_deref() == Ok("RetirementGap") {
        std::process::exit(83);
    }
    let mut deletion_started = false;
    let mut original_removed = false;
    let cleanup = (|| -> io::Result<()> {
        verify_source(
            expected,
            &capture(&retired, expected.metadata.dev(), None, 0)?,
            true,
        )?;
        verify_destination(&retired)?;
        retirement.check()?;
        retirement.fd.sync_all()?;
        parent.sync_all()?;
        deletion_started = true;
        remove_snapshot(&retired, expected, true)?;
        original_removed = true;
        retirement.check()?;
        fs::remove_dir(retirement_directory)?;
        parent.sync_all()
    })();
    cleanup.map_err(|error| {
        if original_removed {
            return format!("La copia verificada está en {} y se retiró el origen, pero falló la limpieza o sincronización final de la carpeta: {error}", destination.display());
        }
        // Restore the original name only if no deletion took place (the complete
        // snapshot still verifies) and nobody has reused that name.
        let complete = !deletion_started || capture(&retired, expected.metadata.dev(), None, 0)
            .and_then(|actual| verify_source(expected, &actual, true)).is_ok();
        let restored = complete && rustix::fs::renameat_with(rustix::fs::CWD, &retired,
            rustix::fs::CWD, source_path, RenameFlags::NOREPLACE).is_ok();
        if restored { let _ = parent.sync_all(); }
        format!("La copia verificada está en {}. No se pudo retirar completamente el origen: {error}. Datos restantes del origen: {}. El retiro puede ser parcial; revisa ambas ubicaciones.", destination.display(), if restored { original } else { &recovery }.display())
    })
}

/// Unlink only the verified names; a new child stops rmdir and remains recoverable.
/// No source chmod: inability to remove a read-only tree is an explicit failure.
fn remove_snapshot(path: &Path, expected: &Snapshot, renamed_root: bool) -> io::Result<()> {
    remove_snapshot_affected(path, expected, renamed_root, &mut BTreeSet::new())
}
fn remove_snapshot_affected(
    path: &Path,
    expected: &Snapshot,
    renamed_root: bool,
    affected_inodes: &mut BTreeSet<(u64, u64)>,
) -> io::Result<()> {
    let current = fs::symlink_metadata(path)?;
    if !same_identity(&expected.metadata, &current) || expected.mount != mount_id(path)? {
        return Err(changed());
    }
    if let Kind::Directory(children) = &expected.kind {
        let dir = directory(path)?;
        let anchored = anchored(&dir);
        if child_names(&anchored)? != children.keys().cloned().collect::<Vec<_>>() {
            return Err(changed());
        }
        for (name, snapshot) in children {
            remove_snapshot_affected(&anchored.join(name), snapshot, false, affected_inodes)?;
        }
        if !same_identity(&current, &fs::symlink_metadata(path)?) {
            return Err(changed());
        }
        fs::remove_dir(path)
    } else {
        let actual = capture(path, current.dev(), None, 0)?;
        verify_source_affected(expected, &actual, renamed_root, affected_inodes)?;
        if !same_metadata(&actual.metadata, &fs::symlink_metadata(path)?, true) {
            return Err(changed());
        }
        fs::remove_file(path)?;
        if expected.metadata.nlink() > 1 {
            affected_inodes.insert((expected.metadata.dev(), expected.metadata.ino()));
        }
        Ok(())
    }
}

fn delete_target(core: &ExplorerCore, path: &str) -> Result<PathBuf, String> {
    let input = Path::new(path);
    // Trailing slash on a symlink must never change deletion into a target walk.
    if path.is_empty() || path.contains('\0') || (path.ends_with('/') && path != "/") {
        return Err(
            "Para eliminar, proporciona una ruta no vacía sin barra final ni bytes NUL".into(),
        );
    }
    let name = input
        .file_name()
        .ok_or("No se puede eliminar la raíz del sistema ni una carpeta especial")?;
    let parent = fs::canonicalize(
        input
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )
    .map_err(|e| format!("No se pudo resolver la carpeta del archivo que se eliminará: {e}"))?;
    let candidate = parent.join(name);
    let metadata = fs::symlink_metadata(&candidate).map_err(|e| {
        format!(
            "No se pudo acceder a {} para eliminarlo: {e}",
            candidate.display()
        )
    })?;
    let resolved = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let home = resolved(&core.home_dir);
    let config = resolved(&core.config_dir);
    let critical = [
        "/etc",
        "/usr",
        "/bin",
        "/sbin",
        "/lib",
        "/lib64",
        "/boot",
        "/dev",
        "/proc",
        "/sys",
        "/root",
        "/var/lib",
        "/var/cache",
        "/var/log",
    ];
    if [
        "/",
        "/tmp",
        "/home",
        "/media",
        "/mnt",
        "/opt",
        "/srv",
        "/lost+found",
    ]
    .iter()
    .any(|path| candidate == Path::new(path))
        || home.starts_with(&candidate)
        || config.starts_with(&candidate)
        || candidate.starts_with(&config)
        || critical.iter().any(|path| candidate.starts_with(path))
        || [
            ".ssh",
            ".gnupg",
            ".config",
            ".local/share/fluent-explorer-tauri",
            ".local/share/tanatl",
        ]
        .iter()
        .any(|path| candidate.starts_with(home.join(path)))
    {
        return Err(format!(
            "No se puede eliminar permanentemente la ubicación protegida {}",
            candidate.display()
        ));
    }
    // A mount point has a different device than its parent; never descend into it.
    if metadata.is_dir()
        && (metadata.dev() != fs::metadata(&parent).map_err(|e| e.to_string())?.dev()
            || mount_id(&candidate).map_err(|e| e.to_string())?
                != mount_id(&parent).map_err(|e| e.to_string())?)
    {
        return Err("No se puede eliminar permanentemente un punto de montaje".into());
    }
    Ok(candidate)
}

pub(super) fn permanent_delete(core: &ExplorerCore, args: &[Value]) -> Result<Value, String> {
    if args
        .get(1)
        .and_then(|options| options.get("confirm"))
        .and_then(Value::as_bool)
        != Some(true)
    {
        return Err(
            "La eliminación permanente requiere confirmación explícita: {confirm:true}".into(),
        );
    }
    let requested: Vec<&str> = match args.first() {
        Some(Value::String(path)) => vec![path],
        Some(Value::Array(paths)) if !paths.is_empty() && paths.len() <= 1000 => paths
            .iter()
            .map(|path| {
                path.as_str()
                    .ok_or("Todas las rutas que se eliminarán deben ser texto")
            })
            .collect::<Result<_, _>>()?,
        _ => {
            return Err(
                "Proporciona una ruta o una lista no vacía con un máximo de 1000 rutas".into(),
            )
        }
    };
    let paths = requested
        .iter()
        .map(|path| delete_target(core, path))
        .collect::<Result<Vec<_>, _>>()?;
    for (index, path) in paths.iter().enumerate() {
        if paths
            .iter()
            .enumerate()
            .any(|(other, candidate)| index != other && path.starts_with(candidate))
        {
            return Err(
                "La selección para eliminar contiene rutas repetidas o superpuestas".into(),
            );
        }
    }
    // Preflight the entire batch before the first irreversible unlink.
    let plans = paths
        .iter()
        .map(|path| {
            let parent = directory(path.parent().unwrap())?;
            let selected = anchored(&parent).join(path.file_name().unwrap());
            let metadata = fs::symlink_metadata(&selected)?;
            let snapshot = capture(&selected, metadata.dev(), None, 0)?;
            Ok((parent, snapshot))
        })
        .collect::<io::Result<Vec<_>>>()
        .map_err(|e| {
            format!("Falló la comprobación previa de eliminación; no se eliminó nada: {e}")
        })?;
    let mut deleted = Vec::new();
    let mut affected_inodes = BTreeSet::new();
    for (path, (parent, snapshot)) in paths.iter().zip(plans) {
        let selected = anchored(&parent).join(path.file_name().unwrap());
        let removal = capture(&selected, snapshot.metadata.dev(), None, 0)
            .and_then(|actual| verify_source_affected(&snapshot, &actual, false, &affected_inodes))
            .and_then(|()| {
                remove_snapshot_affected(&selected, &snapshot, false, &mut affected_inodes)
            });
        if let Err(error) = removal {
            return Err(format!("La eliminación permanente falló en {}: {error}. Esta carpeta puede estar parcialmente eliminada. Rutas ya eliminadas: {}", path.display(), json!(deleted)));
        }
        deleted.push(path.clone());
    }
    Ok(json!({"ok":1,"deleted":deleted}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::{fs::symlink, net::UnixListener};

    fn app(root: &Path) -> ExplorerCore {
        fs::create_dir(root.join("home")).unwrap();
        ExplorerCore::with_dirs(root.join("home"), root.join("config"), root.join("cache")).unwrap()
    }
    fn separate_filesystem(root: &Path) -> Option<tempfile::TempDir> {
        let other = tempfile::tempdir_in("/dev/shm").ok()?;
        if fs::metadata(root).unwrap().dev() == fs::metadata(other.path()).unwrap().dev() {
            return None;
        }
        Some(other)
    }
    #[test]
    fn swapped_staging_directory_never_redirects_io_or_recursively_removes_other_files() {
        use crate::transfers::journal::Event;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let source = root.join("source");
        let dst = root.join("out");
        fs::write(&source, b"chosen").unwrap();
        fs::create_dir(&dst).unwrap();
        let mut replacement = None;
        let mut swap = |event: Event<'_>| -> io::Result<()> {
            if let Event::Stage(name, _) = event {
                let visible = dst.join(name.file_name().unwrap());
                fs::rename(&visible, root.join("original-stage"))?;
                fs::create_dir(&visible)?;
                fs::write(visible.join("personal"), b"keep me")?;
                replacement = Some(visible);
            }
            Ok(())
        };
        let res = transfer_checkpointed(
            &source,
            &dst,
            source.file_name().unwrap(),
            false,
            PublishChoice::New,
            &mut |_, _| Ok(()),
            &mut |_| Ok(()),
            None,
            true,
            Some(&mut swap),
        );
        assert!(res.is_err());
        assert_eq!(
            fs::read(replacement.unwrap().join("personal")).unwrap(),
            b"keep me"
        );
        assert!(source.exists() && !dst.join("source").exists());
    }

    #[test]
    fn managed_cancel_mid_chunk_rolls_back_and_never_retires_source() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source");
        let Some(destination_volume) = separate_filesystem(root.path()) else {
            return;
        };
        let destination = destination_volume.path().to_path_buf();
        fs::write(&source, vec![42u8; 1024 * 1024]).unwrap();
        let mut copied = 0;
        let failure = transfer_managed(
            &source,
            &destination,
            true,
            PublishChoice::New,
            &mut |bytes, _| {
                copied += bytes;
                if copied >= 256 * 1024 {
                    Err(io::Error::new(io::ErrorKind::Interrupted, "cancelada"))
                } else {
                    Ok(())
                }
            },
            &mut |_| Ok(()),
        )
        .err()
        .unwrap();
        assert!(failure.published.is_none());
        assert!(copied < 1024 * 1024);
        assert_eq!(fs::read(&source).unwrap(), vec![42u8; 1024 * 1024]);
        assert_eq!(fs::read_dir(&destination).unwrap().count(), 0);
    }
    #[test]
    fn managed_cancel_at_commit_preserves_original_and_replacement() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("file");
        let destination = root.path().join("destination");
        fs::create_dir(&destination).unwrap();
        fs::write(&source, b"new").unwrap();
        fs::write(destination.join("file"), b"old").unwrap();
        let guard = replacement_guard(&destination.join("file"), &mut |_, _| Ok(())).unwrap();
        let failure = transfer_managed(
            &source,
            &destination,
            true,
            PublishChoice::Replace(guard),
            &mut |_, _| Ok(()),
            &mut |_| Err(io::Error::new(io::ErrorKind::Interrupted, "cancelada")),
        )
        .err()
        .unwrap();
        assert!(failure.published.is_none());
        assert_eq!(fs::read(source).unwrap(), b"new");
        assert_eq!(fs::read(destination.join("file")).unwrap(), b"old");
        assert_eq!(fs::read_dir(destination).unwrap().count(), 1);
    }
    #[test]
    fn managed_raced_new_target_is_not_overwritten_or_renamed_implicitly() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("file");
        let destination = root.path().join("destination");
        fs::create_dir(&destination).unwrap();
        fs::write(&source, b"new").unwrap();
        let failure = transfer_managed(
            &source,
            &destination,
            true,
            PublishChoice::New,
            &mut |_, _| Ok(()),
            &mut |_| {
                fs::write(destination.join("file"), b"raced")?;
                Ok(())
            },
        )
        .err()
        .unwrap();
        assert!(failure.published.is_none());
        assert_eq!(fs::read(source).unwrap(), b"new");
        assert_eq!(fs::read(destination.join("file")).unwrap(), b"raced");
        assert!(!destination.join("file (1)").exists());
    }

    #[test]
    fn replacement_race_in_commit_gap_restores_the_new_external_entry() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("file");
        let destination = root.path().join("destination");
        fs::create_dir(&destination).unwrap();
        fs::write(&source, b"copy").unwrap();
        fs::write(destination.join("file"), b"old").unwrap();
        let guard = replacement_guard(&destination.join("file"), &mut |_, _| Ok(())).unwrap();
        let failure = transfer_managed(
            &source,
            &destination,
            true,
            PublishChoice::Replace(guard),
            &mut |_, _| Ok(()),
            &mut |_| {
                fs::write(
                    destination.join("file"),
                    b"external writer after verification",
                )?;
                Ok(())
            },
        )
        .err()
        .unwrap();
        assert!(failure.published.is_none());
        assert_eq!(fs::read(&source).unwrap(), b"copy");
        assert_eq!(
            fs::read(destination.join("file")).unwrap(),
            b"external writer after verification"
        );
        assert_eq!(fs::read_dir(destination).unwrap().count(), 1);
    }
    #[test]
    fn cancellation_during_staging_verification_cleans_only_our_copy() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("file");
        let destination = root.path().join("destination");
        fs::create_dir(&destination).unwrap();
        fs::write(&source, b"original").unwrap();
        let failure = transfer_managed(
            &source,
            &destination,
            false,
            PublishChoice::New,
            &mut |_, path| {
                if path.components().any(|part| {
                    part.as_os_str()
                        .to_string_lossy()
                        .starts_with(".fluent-transfer-")
                }) {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelada"));
                }
                Ok(())
            },
            &mut |_| Ok(()),
        )
        .err()
        .unwrap();
        assert!(failure.published.is_none());
        assert_eq!(fs::read(source).unwrap(), b"original");
        assert_eq!(fs::read_dir(destination).unwrap().count(), 0);
    }

    #[test]
    fn managed_same_filesystem_move_keeps_inode_and_never_allocates_staging() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("file");
        let destination = root.path().join("destination");
        fs::create_dir(&destination).unwrap();
        fs::write(&source, b"original").unwrap();
        let inode = fs::metadata(&source).unwrap().ino();
        fs::write(destination.join("file"), b"existing").unwrap();
        let mut commit_signals = Vec::new();
        let result = transfer_managed(
            &source,
            &destination,
            true,
            PublishChoice::KeepBoth,
            &mut |bytes, _| {
                assert_eq!(bytes, 0);
                Ok(())
            },
            &mut |committing| {
                commit_signals.push(committing);
                assert_eq!(fs::read_dir(&destination)?.count(), 1);
                Ok(())
            },
        )
        .ok()
        .unwrap();
        assert_eq!(commit_signals, vec![true]);
        assert!(!source.exists());
        assert_eq!(
            fs::metadata(destination.join("file (1)")).unwrap().ino(),
            inode
        );
        assert_eq!(fs::read(destination.join("file")).unwrap(), b"existing");
        assert_eq!(result["sourceRetained"], false);
        assert_eq!(fs::read_dir(destination).unwrap().count(), 2);
    }
    #[test]
    fn managed_cross_device_move_reopens_cancellation_after_rename_fallback() {
        let root = tempfile::tempdir().unwrap();
        let Some(destination) = separate_filesystem(root.path()) else {
            return;
        };
        let source = root.path().join("file");
        fs::write(&source, b"cross device").unwrap();
        let mut commit_signals = Vec::new();
        let result = transfer_managed(
            &source,
            destination.path(),
            true,
            PublishChoice::New,
            &mut |_, _| Ok(()),
            &mut |committing| {
                commit_signals.push(committing);
                Ok(())
            },
        )
        .ok()
        .unwrap();
        assert_eq!(commit_signals, vec![true, false, true]);
        assert!(!source.exists());
        assert_eq!(result["action"], "moved");
        assert_eq!(
            fs::read(destination.path().join("file")).unwrap(),
            b"cross device"
        );
    }

    #[test]
    fn published_copy_is_reported_when_a_changed_original_cannot_be_retired() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("file");
        let destination = root.path().join("destination");
        fs::create_dir(&destination).unwrap();
        fs::write(&source, b"original").unwrap();
        fs::write(destination.join("file"), b"previous").unwrap();
        let guard = replacement_guard(&destination.join("file"), &mut |_, _| Ok(())).unwrap();
        let failure = transfer_managed(
            &source,
            &destination,
            true,
            PublishChoice::Replace(guard),
            &mut |_, _| {
                if fs::read(destination.join("file")).is_ok_and(|bytes| bytes == b"original") {
                    fs::write(&source, b"edited by another program")?;
                }
                Ok(())
            },
            &mut |_| Ok(()),
        )
        .err()
        .unwrap();
        let published = failure.published.unwrap();
        assert_eq!(published["target"], json!(destination.join("file")));
        assert_eq!(published["sourceRetained"], true);
        assert_eq!(fs::read(source).unwrap(), b"edited by another program");
        assert_eq!(fs::read(destination.join("file")).unwrap(), b"original");
        assert!(failure.message.contains("Datos restantes del origen"));
    }

    #[test]
    fn actual_cross_device_move_preserves_tree_links_metadata_and_collisions() {
        let source_volume = tempfile::tempdir().unwrap();
        let Some(destination) = separate_filesystem(source_volume.path()) else {
            return;
        };
        let tree = source_volume.path().join("tree");
        fs::create_dir_all(tree.join("nested")).unwrap();
        let file = tree.join("nested/data.bin");
        fs::write(&file, [0u8, 42, 255, 10]).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        let mtime = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1234567890);
        File::open(&file)
            .unwrap()
            .set_times(FileTimes::new().set_modified(mtime))
            .unwrap();
        fs::hard_link(&file, tree.join("hardlink")).unwrap();
        symlink("nested/data.bin", tree.join("relative")).unwrap();
        symlink("/missing", tree.join("broken")).unwrap();
        fs::create_dir(destination.path().join("tree")).unwrap();
        symlink("/missing", destination.path().join("tree (1)")).unwrap();
        let expected = capture(&tree, fs::metadata(&tree).unwrap().dev(), None, 0).unwrap();
        let result = super::super::move_to(&tree, destination.path()).unwrap();
        assert_eq!(
            result,
            json!({"ok":1,"action":"kept_both","newName":"tree (2)"})
        );
        assert!(!tree.exists());
        let copied = destination.path().join("tree (2)");
        let actual = capture(&copied, fs::metadata(&copied).unwrap().dev(), None, 0).unwrap();
        verify_copy(&expected, &actual).unwrap();
        assert_eq!(
            fs::metadata(copied.join("nested/data.bin")).unwrap().ino(),
            fs::metadata(copied.join("hardlink")).unwrap().ino()
        );
        assert_eq!(
            fs::read_link(copied.join("broken")).unwrap(),
            Path::new("/missing")
        );
        assert_eq!(fs::read_dir(source_volume.path()).unwrap().count(), 0);
        assert_eq!(fs::read_dir(destination.path()).unwrap().count(), 3);
    }
    #[test]
    fn actual_cross_device_file_and_broken_symlink_move() {
        let source_volume = tempfile::tempdir().unwrap();
        let Some(destination) = separate_filesystem(source_volume.path()) else {
            return;
        };
        let file = source_volume.path().join("single.txt");
        fs::write(&file, "cross filesystem bytes").unwrap();
        super::super::move_to(&file, destination.path()).unwrap();
        assert!(!file.exists());
        assert_eq!(
            fs::read_to_string(destination.path().join("single.txt")).unwrap(),
            "cross filesystem bytes"
        );
        let link = source_volume.path().join("broken");
        symlink("../missing-target", &link).unwrap();
        super::super::move_to(&link, destination.path()).unwrap();
        assert!(fs::symlink_metadata(link).is_err());
        assert_eq!(
            fs::read_link(destination.path().join("broken")).unwrap(),
            Path::new("../missing-target")
        );
    }
    #[test]
    fn copy_or_move_rolls_back_before_publication_on_error_or_cancellation() {
        for moving in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let source = root.path().join("source");
            let destination = root.path().join("destination");
            fs::create_dir_all(source.join("nested")).unwrap();
            fs::create_dir(&destination).unwrap();
            fs::write(source.join("nested/data"), "retain these bytes").unwrap();
            let error = transfer_with_checkpoint(&source, &destination, moving, || {
                Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"))
            })
            .unwrap_err();
            assert!(error.contains("cancelled"), "{error}");
            assert_eq!(
                fs::read_to_string(source.join("nested/data")).unwrap(),
                "retain these bytes"
            );
            assert_eq!(fs::read_dir(&destination).unwrap().count(), 0);
        }
    }
    #[test]
    fn source_content_changes_after_copy_prevent_source_removal_and_publication() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source");
        let destination = root.path().join("out");
        fs::create_dir(&destination).unwrap();
        fs::write(&source, "initial").unwrap();
        let error = transfer_with_checkpoint(&source, &destination, true, || {
            fs::write(&source, "concurrent new content")
        })
        .unwrap_err();
        assert!(error.contains("cambiaron"), "{error}");
        assert_eq!(
            fs::read_to_string(&source).unwrap(),
            "concurrent new content"
        );
        assert_eq!(fs::read_dir(destination).unwrap().count(), 0);
    }
    #[test]
    fn changing_directory_entries_or_symlink_target_is_detected() {
        for change_link in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let source = root.path().join("source");
            let destination = root.path().join("out");
            fs::create_dir(&source).unwrap();
            fs::create_dir(&destination).unwrap();
            symlink("/old", source.join("link")).unwrap();
            let result = transfer_with_checkpoint(&source, &destination, true, || {
                if change_link {
                    fs::remove_file(source.join("link"))?;
                    symlink("/new", source.join("link"))
                } else {
                    fs::write(source.join("new-file"), "new")
                }
            });
            assert!(result.is_err());
            assert!(source.exists());
            assert_eq!(fs::read_dir(destination).unwrap().count(), 0);
        }
    }
    #[test]
    fn unsupported_file_copy_does_not_publish_or_delete_source() {
        let root = tempfile::tempdir().unwrap();
        let tree = root.path().join("tree");
        let destination = root.path().join("out");
        fs::create_dir(&tree).unwrap();
        fs::create_dir(&destination).unwrap();
        fs::write(tree.join("regular"), "retained").unwrap();
        let _socket = UnixListener::bind(tree.join("socket")).unwrap();
        assert!(copy_or_move_across(&tree, &destination, true).is_err());
        assert_eq!(
            fs::read_to_string(tree.join("regular")).unwrap(),
            "retained"
        );
        assert_eq!(fs::read_dir(destination).unwrap().count(), 0);
    }
    #[test]
    fn user_xattrs_survive_verified_copy_when_supported() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("file");
        let destination = root.path().join("out");
        fs::create_dir(&destination).unwrap();
        fs::write(&source, "data").unwrap();
        match rustix::fs::lsetxattr(
            &source,
            "user.fluent-test",
            b"metadata",
            rustix::fs::XattrFlags::empty(),
        ) {
            Ok(()) => (),
            Err(rustix::io::Errno::NOTSUP) => return,
            Err(error) => panic!("{error}"),
        }
        copy_or_move_across(&source, &destination, false).unwrap();
        assert_eq!(
            attributes(&source).unwrap(),
            attributes(&destination.join("file")).unwrap()
        );
    }
    #[test]
    fn delete_requires_confirmation_and_validates_the_whole_batch() {
        let root = tempfile::tempdir().unwrap();
        let core = app(root.path());
        let file = root.path().join("keep");
        fs::write(&file, "preserve").unwrap();
        assert!(core.call("permanentDelete", json!([file])).is_err());
        assert!(core
            .call("permanentDelete", json!([file, {"confirm":false}]))
            .is_err());
        assert!(core
            .call(
                "permanentDelete",
                json!([[file, core.home_dir], {"confirm":true}])
            )
            .is_err());
        assert!(core
            .call("permanentDelete", json!([[file, file], {"confirm":true}]))
            .is_err());
        assert!(core
            .call(
                "permanentDelete",
                json!([[file, root.path().join("missing")], {"confirm":true}])
            )
            .is_err());
        assert_eq!(fs::read_to_string(file).unwrap(), "preserve");
    }
    #[test]
    fn delete_refuses_critical_roots_ancestors_and_aliased_configuration() {
        let root = tempfile::tempdir().unwrap();
        let core = app(root.path());
        let ssh = core.home_dir.join(".ssh");
        fs::create_dir(&ssh).unwrap();
        fs::write(ssh.join("fixture"), "preserve").unwrap();
        fs::write(core.config_dir.join("settings.json"), "preserve").unwrap();
        symlink(&core.config_dir, root.path().join("config-alias")).unwrap();
        for protected in [
            Path::new("/"),
            Path::new("/tmp"),
            Path::new("/etc"),
            Path::new("/etc/passwd"),
            &core.home_dir,
            root.path(),
            &ssh,
            &core.config_dir,
            &root.path().join("config-alias/settings.json"),
        ] {
            assert!(
                core.call("permanentDelete", json!([protected, {"confirm":true}]))
                    .is_err(),
                "{}",
                protected.display()
            );
        }
        assert_eq!(fs::read_to_string(ssh.join("fixture")).unwrap(), "preserve");
        assert_eq!(
            fs::read_to_string(core.config_dir.join("settings.json")).unwrap(),
            "preserve"
        );
    }
    #[test]
    fn delete_regular_tree_and_links_never_follows_symlink_targets() {
        let root = tempfile::tempdir().unwrap();
        let core = app(root.path());
        let outside = root.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("retain"), "valuable fixture").unwrap();
        let tree = root.path().join("tree");
        fs::create_dir_all(tree.join("nested")).unwrap();
        fs::write(tree.join("nested/data"), "remove").unwrap();
        symlink(&outside, tree.join("outside-link")).unwrap();
        symlink(&core.home_dir, tree.join("home-link")).unwrap();
        symlink("/missing", tree.join("broken")).unwrap();
        let result = core
            .call("permanentDelete", json!([[tree], {"confirm":true}]))
            .unwrap();
        assert_eq!(result["ok"], 1);
        assert!(!tree.exists());
        assert!(core.home_dir.exists());
        assert_eq!(
            fs::read_to_string(outside.join("retain")).unwrap(),
            "valuable fixture"
        );
        let link = root.path().join("directory-link");
        symlink(&outside, &link).unwrap();
        assert!(core
            .call(
                "permanentDelete",
                json!([format!("{}/", link.display()), {"confirm":true}])
            )
            .is_err());
        core.call("permanentDelete", json!([link, {"confirm":true}]))
            .unwrap();
        assert!(fs::symlink_metadata(link).is_err());
        assert!(outside.join("retain").exists());
    }
    #[test]
    fn changed_snapshot_is_not_removed_and_cleanup_does_not_follow_links() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("file");
        fs::write(&source, "initial").unwrap();
        let expected = capture(&source, fs::metadata(&source).unwrap().dev(), None, 0).unwrap();
        fs::write(&source, "concurrent new bytes").unwrap();
        assert!(remove_snapshot(&source, &expected, false).is_err());
        assert_eq!(fs::read_to_string(&source).unwrap(), "concurrent new bytes");
        let partial = root.path().join("partial");
        fs::create_dir(&partial).unwrap();
        symlink(&source, partial.join("link")).unwrap();
        cleanup_owned_tree(&partial).unwrap();
        assert!(source.exists());
    }
    #[test]
    fn tampered_staging_does_not_publish_or_remove_the_original() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("file.txt");
        let destination = root.path().join("out");
        fs::write(&source, "original bytes").unwrap();
        fs::create_dir(&destination).unwrap();
        let error = transfer_with_checkpoint(&source, &destination, true, || {
            let stage = fs::read_dir(&destination)?.next().unwrap()?.path();
            fs::write(stage.join("payload"), "corrupted bytes")
        })
        .unwrap_err();
        assert!(error.to_lowercase().contains("no se verific"), "{error}");
        assert_eq!(fs::read_to_string(source).unwrap(), "original bytes");
        assert_eq!(fs::read_dir(destination).unwrap().count(), 0);
    }
    #[test]
    fn changed_source_after_publication_is_restored_without_overwriting() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("file.txt");
        let destination = root.path().join("out");
        fs::create_dir(&destination).unwrap();
        fs::write(&source, "original bytes").unwrap();
        let expected = capture(&source, fs::metadata(&source).unwrap().dev(), None, 0).unwrap();
        copy_or_move_across(&source, &destination, false).unwrap();
        fs::write(&source, "new concurrent bytes").unwrap();
        let parent = directory(root.path()).unwrap();
        let error = retire_source(
            &anchored(&parent).join("file.txt"),
            &parent,
            &source,
            &expected,
            &destination.join("file.txt"),
            |_| Ok(()),
            |_| Ok(()),
        )
        .unwrap_err();
        assert!(error.contains("Los datos cambiaron"), "{error}");
        assert_eq!(fs::read_to_string(source).unwrap(), "new concurrent bytes");
        assert_eq!(
            fs::read_to_string(destination.join("file.txt")).unwrap(),
            "original bytes"
        );
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 2);
    }
    #[test]
    fn retirement_failure_retains_all_bytes_and_reports_recovery_path() {
        if rustix::process::geteuid().as_raw() == 0 {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let Some(destination) = separate_filesystem(root.path()) else {
            return;
        };
        let tree = root.path().join("tree");
        fs::create_dir_all(tree.join("z-locked")).unwrap();
        fs::write(tree.join("a-removed-first"), "preserved in verified copy").unwrap();
        fs::write(tree.join("z-locked/file"), "retained in both copies").unwrap();
        fs::set_permissions(tree.join("z-locked"), fs::Permissions::from_mode(0o500)).unwrap();
        let error = super::super::move_to(&tree, destination.path()).unwrap_err();
        assert!(error.contains("Datos restantes del origen:"), "{error}");
        assert!(error.contains("El retiro puede ser parcial"), "{error}");
        let retained = fs::read_dir(root.path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path()
            .join("source");
        assert!(error.contains(retained.to_str().unwrap()), "{error}");
        assert_eq!(
            fs::read_to_string(retained.join("z-locked/file")).unwrap(),
            "retained in both copies"
        );
        assert_eq!(
            fs::read_to_string(destination.path().join("tree/a-removed-first")).unwrap(),
            "preserved in verified copy"
        );
        assert_eq!(
            fs::read_to_string(destination.path().join("tree/z-locked/file")).unwrap(),
            "retained in both copies"
        );
        fs::set_permissions(retained.join("z-locked"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(
            destination.path().join("tree/z-locked"),
            fs::Permissions::from_mode(0o700),
        )
        .unwrap();
    }
    #[test]
    fn permanent_directory_deletion_failure_is_explicitly_partial() {
        if rustix::process::geteuid().as_raw() == 0 {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let core = app(root.path());
        let tree = root.path().join("tree");
        fs::create_dir_all(tree.join("z-locked")).unwrap();
        fs::write(tree.join("a-removed-first"), "remove").unwrap();
        fs::write(tree.join("z-locked/file"), "retain").unwrap();
        fs::set_permissions(tree.join("z-locked"), fs::Permissions::from_mode(0o500)).unwrap();
        let error = core
            .call("permanentDelete", json!([tree, {"confirm":true}]))
            .unwrap_err();
        assert!(error.contains("parcialmente eliminada"), "{error}");
        assert!(!tree.join("a-removed-first").exists());
        assert_eq!(
            fs::read_to_string(tree.join("z-locked/file")).unwrap(),
            "retain"
        );
        fs::set_permissions(tree.join("z-locked"), fs::Permissions::from_mode(0o700)).unwrap();
    }
    #[test]
    fn copy_readable_root_owned_file_uses_the_receiving_users_ownership() {
        let root = tempfile::tempdir().unwrap();
        let source = ["/etc/hostname", "/etc/hosts"]
            .iter()
            .map(Path::new)
            .find(|path| {
                fs::metadata(path).is_ok_and(|metadata| metadata.is_file() && metadata.uid() == 0)
                    && File::open(path).is_ok()
            });
        let Some(source) = source else {
            return;
        };
        let result = super::super::copy(source, root.path(), true).unwrap();
        assert_eq!(result["ok"], 1);
        let destination = root.path().join(source.file_name().unwrap());
        assert_eq!(fs::read(&destination).unwrap(), fs::read(source).unwrap());
        assert_eq!(
            fs::metadata(&destination).unwrap().uid(),
            rustix::process::geteuid().as_raw()
        );
        if rustix::process::geteuid().as_raw() != 0 {
            assert!(result["metadataWarnings"].is_array());
        }
    }
    #[test]
    fn copy_can_report_metadata_drift_but_move_still_requires_exact_metadata() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source");
        let destination = root.path().join("destination");
        fs::write(&source, "same data").unwrap();
        fs::write(&destination, "same data").unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o640)).unwrap();
        fs::set_permissions(&destination, fs::Permissions::from_mode(0o600)).unwrap();
        let expected = capture(&source, fs::metadata(&source).unwrap().dev(), None, 0).unwrap();
        let actual = capture(
            &destination,
            fs::metadata(&destination).unwrap().dev(),
            None,
            0,
        )
        .unwrap();
        verify_copy_with_policy(&expected, &actual, false).unwrap();
        assert!(verify_copy_with_policy(&expected, &actual, true).is_err());
        assert!(!metadata_copied_exactly(&expected, &actual));
    }
    #[test]
    fn deletion_batch_handles_selected_hardlinks_and_links_across_selected_trees() {
        for separate_trees in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let core = app(root.path());
            let (first, second) = if separate_trees {
                let first = root.path().join("first");
                let second = root.path().join("second");
                fs::create_dir(&first).unwrap();
                fs::create_dir(&second).unwrap();
                fs::write(first.join("data"), "shared").unwrap();
                fs::hard_link(first.join("data"), second.join("data")).unwrap();
                (first, second)
            } else {
                let first = root.path().join("first");
                let second = root.path().join("second");
                fs::write(&first, "shared").unwrap();
                fs::hard_link(&first, &second).unwrap();
                (first, second)
            };
            let result = core
                .call(
                    "permanentDelete",
                    json!([[first, second], {"confirm":true}]),
                )
                .unwrap();
            assert_eq!(result["deleted"].as_array().unwrap().len(), 2);
            assert!(!first.exists());
            assert!(!second.exists());
        }
    }
    #[test]
    fn legitimate_files_under_var_tmp_and_user_runtime_can_be_permanently_deleted() {
        let owner = tempfile::tempdir().unwrap();
        let core = app(owner.path());
        for base in [
            PathBuf::from("/var/tmp"),
            PathBuf::from(format!("/run/user/{}", rustix::process::geteuid().as_raw())),
        ] {
            let Ok(root) = tempfile::Builder::new()
                .prefix("fluent-delete-fixture-")
                .tempdir_in(&base)
            else {
                continue;
            };
            let source = root.path().join("document.txt");
            fs::write(&source, "synthetic fixture only").unwrap();
            core.call("permanentDelete", json!([source, {"confirm":true}]))
                .unwrap();
            assert!(!source.exists());
        }
    }
}
