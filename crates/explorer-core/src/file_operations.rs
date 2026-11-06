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
    io::Error::other("Source changed during the operation; its remaining data was retained")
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
            "Filesystem mount identity is unavailable",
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
    )
}
fn capture_inner(
    path: &Path,
    device: u64,
    mount: u64,
    destination: Option<&Path>,
    depth: usize,
    hardlinks: &mut BTreeMap<(u64, u64), PathBuf>,
    strict_metadata: bool,
) -> io::Result<Snapshot> {
    if depth > 256 {
        return Err(io::Error::other(
            "Directory nesting exceeds the safe operation limit",
        ));
    }
    let before = fs::symlink_metadata(path)?;
    if before.dev() != device || mount_id(path)? != mount {
        return Err(io::Error::other(
            "Refusing to traverse a nested filesystem mount",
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
        let mut hash = Sha256::new();
        let mut buffer = vec![0u8; 128 * 1024];
        loop {
            let length = source.read(&mut buffer)?;
            if length == 0 {
                break;
            }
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
            "Only regular files, directories and symbolic links can be transferred or permanently deleted"));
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
            "Copied metadata did not verify; source retained",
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
                "Copied content did not verify; source retained",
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
    Err(io::Error::other("Too many destination name collisions"))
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
    let source_parent = directory(source.parent().ok_or("Source parent unavailable")?)
        .map_err(|e| e.to_string())?;
    let destination_parent = directory(destination).map_err(|e| e.to_string())?;
    let name = source
        .file_name()
        .ok_or("Cannot transfer a filesystem root")?;
    let source_path = anchored(&source_parent).join(name);
    let destination_path = anchored(&destination_parent);
    let stage = tempfile::Builder::new()
        .prefix(".fluent-transfer-")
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
                    return Err(format!("Transfer failed: {error}; source retained. Partial staging remains at {}: {cleanup}", destination.join(retained.file_name().unwrap()).display()));
                }
            }
            return Err(format!("Transfer failed; source retained: {error}"));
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
                return Err(format!("Publishing copy failed: {error}; source retained. Partial staging remains at {}: {cleanup}", destination.join(retained.file_name().unwrap()).display()));
            }
            return Err(format!("Publishing copy failed; source retained: {error}"));
        }
    };
    let published = destination.join(&published_name);
    // A durable destination (including its directory entry) precedes retirement.
    destination_parent.sync_all().map_err(|e| {
        format!(
            "Copy exists at {}; source retained because directory sync failed: {e}",
            published.display()
        )
    })?;
    if moving {
        retire_source(&source_path, &source_parent, source, &snapshot, &published)?;
    }
    let mut result = if number == 0 {
        json!({"ok":1,"action":if moving {"moved"} else {"copied"}})
    } else {
        json!({"ok":1,"action":"kept_both","newName":published_name.to_string_lossy()})
    };
    if !moving && metadata_warning {
        result["metadataWarnings"] = json!(["The copy was verified, but destination ownership, permissions, timestamps, extended attributes or hardlink identity differ from the source."]);
    }
    Ok(result)
}

fn retire_source(
    source_path: &Path,
    parent: &File,
    original: &Path,
    expected: &Snapshot,
    destination: &Path,
) -> Result<(), String> {
    // Keep a changed or partially removed original in an explicit recovery path;
    // never let TempDir's destructor remove source data after a cleanup failure.
    let retirement = tempfile::Builder::new()
        .prefix(".fluent-retained-")
        .tempdir_in(anchored(parent))
        .map_err(|e| {
            format!(
                "Verified copy exists at {}; source retained at {}: {e}",
                destination.display(),
                original.display()
            )
        })?;
    let retired = retirement.path().join("source");
    let recovery = original
        .parent()
        .unwrap()
        .join(retirement.path().file_name().unwrap())
        .join("source");
    if let Err(error) = rustix::fs::renameat_with(
        rustix::fs::CWD,
        source_path,
        rustix::fs::CWD,
        &retired,
        RenameFlags::NOREPLACE,
    ) {
        return Err(format!(
            "Verified copy exists at {}; original retained: {error}",
            destination.display()
        ));
    }
    let retirement_directory = retirement.keep();
    let mut deletion_started = false;
    let mut original_removed = false;
    let cleanup = (|| -> io::Result<()> {
        verify_source(
            expected,
            &capture(&retired, expected.metadata.dev(), None, 0)?,
            true,
        )?;
        deletion_started = true;
        remove_snapshot(&retired, expected, true)?;
        original_removed = true;
        fs::remove_dir(&retirement_directory)?;
        parent.sync_all()
    })();
    cleanup.map_err(|error| {
        if original_removed {
            return format!("Verified copy exists at {} and the source was removed, but final directory cleanup or sync failed: {error}", destination.display());
        }
        // Restore the original name only if no deletion took place (the complete
        // snapshot still verifies) and nobody has reused that name.
        let complete = !deletion_started || capture(&retired, expected.metadata.dev(), None, 0)
            .and_then(|actual| verify_source(expected, &actual, true)).is_ok();
        let restored = complete && rustix::fs::renameat_with(rustix::fs::CWD, &retired,
            rustix::fs::CWD, source_path, RenameFlags::NOREPLACE).is_ok();
        if restored { let _ = fs::remove_dir(&retirement_directory); }
        format!("Verified copy exists at {}. Source retirement failed: {error}. Remaining original data: {}. Deletion may be partial; inspect both locations.", destination.display(), if restored { original } else { &recovery }.display())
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
        return Err("Deletion requires a non-empty path without a trailing slash or NUL".into());
    }
    let name = input
        .file_name()
        .ok_or("Refusing to delete a root or special directory")?;
    let parent = fs::canonicalize(
        input
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )
    .map_err(|e| format!("Resolve deletion parent: {e}"))?;
    let candidate = parent.join(name);
    let metadata = fs::symlink_metadata(&candidate)
        .map_err(|e| format!("Delete {}: {e}", candidate.display()))?;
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
        ]
        .iter()
        .any(|path| candidate.starts_with(home.join(path)))
    {
        return Err(format!(
            "Refusing permanent deletion of protected location {}",
            candidate.display()
        ));
    }
    // A mount point has a different device than its parent; never descend into it.
    if metadata.is_dir()
        && (metadata.dev() != fs::metadata(&parent).map_err(|e| e.to_string())?.dev()
            || mount_id(&candidate).map_err(|e| e.to_string())?
                != mount_id(&parent).map_err(|e| e.to_string())?)
    {
        return Err("Refusing permanent deletion of a filesystem mount point".into());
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
        return Err("Permanent deletion requires explicit confirmation: {confirm:true}".into());
    }
    let requested: Vec<&str> = match args.first() {
        Some(Value::String(path)) => vec![path],
        Some(Value::Array(paths)) if !paths.is_empty() && paths.len() <= 1000 => paths
            .iter()
            .map(|path| path.as_str().ok_or("Every deletion path must be a string"))
            .collect::<Result<_, _>>()?,
        _ => return Err("Provide one path or a non-empty array of at most 1000 paths".into()),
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
            return Err("Deletion selection contains duplicate or overlapping paths".into());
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
        .map_err(|e| format!("Deletion preflight failed; nothing deleted: {e}"))?;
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
            return Err(format!("Permanent deletion failed at {}: {error}. This directory may be partly deleted. Completed paths: {}", path.display(), json!(deleted)));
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
        assert!(error.contains("changed"), "{error}");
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
        assert!(error.contains("did not verify"), "{error}");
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
        )
        .unwrap_err();
        assert!(error.contains("Source changed"), "{error}");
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
        assert!(error.contains("Remaining original data:"), "{error}");
        assert!(error.contains("Deletion may be partial"), "{error}");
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
        assert!(error.contains("partly deleted"), "{error}");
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
