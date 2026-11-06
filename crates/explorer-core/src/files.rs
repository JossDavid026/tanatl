use crate::{string_arg, ExplorerCore};
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::{
    collections::HashSet,
    fs::{self, Metadata, OpenOptions},
    io,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    time::SystemTime,
};

const IMAGES: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "bmp", "webp", "svg", "ico", "tiff", "avif", "heic",
];
const VIDEOS: &[&str] = &[
    "mp4", "avi", "mkv", "mov", "webm", "flv", "wmv", "m4v", "mpg", "mpeg", "3gp",
];

pub(crate) fn call(
    core: &ExplorerCore,
    method: &str,
    args: &[Value],
) -> Option<Result<Value, String>> {
    if ![
        "homedir",
        "quickPaths",
        "readdir",
        "readdirPaged",
        "stat",
        "mkdir",
        "copy",
        "smartCopy",
        "copyFile",
        "moveTo",
        "rename",
        "smartRename",
        "trash",
        "permanentDelete",
        "openFile",
        "openTerminal",
        "getAppsForFile",
        "openWith",
        "netListMounted",
    ]
    .contains(&method)
    {
        return None;
    }
    Some((|| match method {
        "homedir" => Ok(json!(core.home_dir)),
        "quickPaths" => Ok(quick_paths(core)),
        "readdir" | "readdirPaged" => {
            let path = Path::new(string_arg(args, 0)?);
            let offset = args
                .get(1)
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .min(usize::MAX as u64) as usize;
            let limit = args
                .get(2)
                .and_then(Value::as_u64)
                .unwrap_or(200)
                .min(10_000) as usize;
            read_dir(
                path,
                if method == "readdirPaged" {
                    Some((offset, limit))
                } else {
                    None
                },
            )
        }
        "stat" => {
            let path = Path::new(string_arg(args, 0)?);
            let meta = fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
            Ok(
                json!({"ok":1,"stats":{"size":meta.len(),"created":iso(meta.created().ok()),"modified":iso(meta.modified().ok()),"permissions":format!("{:o}",meta.mode() & 0o777),"isDirectory":meta.is_dir()}}),
            )
        }
        "mkdir" => {
            fs::create_dir_all(string_arg(args, 0)?).map_err(|e| e.to_string())?;
            Ok(json!({"ok":1}))
        }
        "copy" | "smartCopy" | "copyFile" => copy(
            Path::new(string_arg(args, 0)?),
            Path::new(string_arg(args, 1)?),
            method == "copyFile",
        ),
        "moveTo" => move_to(
            Path::new(string_arg(args, 0)?),
            Path::new(string_arg(args, 1)?),
        ),
        "rename" | "smartRename" => rename(Path::new(string_arg(args, 0)?), string_arg(args, 1)?),
        "trash" => {
            trash::delete(string_arg(args, 0)?).map_err(|e| e.to_string())?;
            Ok(json!({"ok":1}))
        }
        "permanentDelete" => Err(
            "Permanent deletion is unavailable in this initial Rust migration. Use Trash instead."
                .into(),
        ),
        "openFile" => {
            let p = absolute_existing(string_arg(args, 0)?)?;
            run(Command::new("xdg-open").arg(p))?;
            Ok(json!({"ok":1}))
        }
        "openTerminal" => open_terminal(string_arg(args, 0)?),
        "getAppsForFile" => apps_for_file(core, string_arg(args, 0)?),
        "openWith" => {
            let path = absolute_existing(string_arg(args, 0)?)?;
            let desktop = string_arg(args, 1)?;
            valid_desktop(desktop)?;
            run(Command::new("gtk-launch").args([desktop]).arg(path))?;
            Ok(json!({"ok":1}))
        }
        "netListMounted" => mounted(),
        _ => unreachable!(),
    })())
}

fn iso(time: Option<SystemTime>) -> String {
    time.map(|t| DateTime::<Utc>::from(t).to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_default()
}
fn millis(time: Option<SystemTime>) -> u64 {
    time.and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|d| d.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

pub(crate) fn entry(path: &Path, meta: &Metadata) -> Value {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let ext = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    let modified = iso(meta.modified().ok());
    json!({"name":name,"path":path,"ext":ext,"isImage":IMAGES.contains(&ext.as_str()),"isVideo":VIDEOS.contains(&ext.as_str()),"isDirectory":meta.is_dir(),"size":meta.len(),"modified":modified.get(..10).unwrap_or(""),"modifiedMs":millis(meta.modified().ok()),"createdMs":millis(meta.created().ok()),"permissions":format!("{:o}",meta.mode() & 0o777),"isSymlink":meta.file_type().is_symlink()})
}

fn read_dir(path: &Path, page: Option<(usize, usize)>) -> Result<Value, String> {
    let mut entries = fs::read_dir(path)
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    entries.retain(|e| !e.file_name().to_string_lossy().starts_with('.'));
    entries.sort_by_key(|e| e.file_name());
    let total = entries.len();
    let (offset, limit) = page.unwrap_or((0, total));
    let entries = entries
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|e| {
            let path = e.path();
            // Follow links for browsing, but keep a broken link visible and marked stale.
            match fs::metadata(&path) {
                Ok(meta) => Ok(entry(&path, &meta)),
                Err(error) => {
                    let meta = fs::symlink_metadata(&path).map_err(|_| error.to_string())?;
                    let mut value = entry(&path, &meta);
                    value["stale"] = json!(true);
                    value["metadataError"] = json!(error.to_string());
                    Ok(value)
                }
            }
        })
        .collect::<Result<Vec<_>, String>>()?;
    let mut result = json!({"ok":1,"entries":entries});
    if page.is_some() {
        result["total"] = json!(total);
        result["hasMore"] = json!(offset.saturating_add(limit) < total);
    }
    Ok(result)
}

fn quick_paths(core: &ExplorerCore) -> Value {
    let resolve =
        |dir: Option<PathBuf>, fallback: &str| dir.unwrap_or_else(|| core.home_dir.join(fallback));
    json!({"home":core.home_dir,"desktop":resolve(dirs::desktop_dir(),"Desktop"),"documents":resolve(dirs::document_dir(),"Documents"),"downloads":resolve(dirs::download_dir(),"Downloads"),"music":resolve(dirs::audio_dir(),"Music"),"pictures":resolve(dirs::picture_dir(),"Pictures"),"videos":resolve(dirs::video_dir(),"Videos"),"trash":dirs::data_dir().unwrap_or_else(||core.home_dir.join(".local/share")).join("Trash/files")})
}

fn copy(source: &Path, destination_dir: &Path, files_only: bool) -> Result<Value, String> {
    let (source_meta, _, parent, original) = transfer_target(source, destination_dir, "copy")?;
    if files_only && source_meta.is_dir() {
        return Err("copyFile cannot copy a directory".into());
    }
    let name = source.file_name().ok_or("Cannot copy a filesystem root")?;
    // Exclusive creation handles both existing paths and concurrent copies without clobbering.
    for n in 0..10_000 {
        let destination = if n == 0 {
            original.clone()
        } else {
            parent.join(duplicate_name(name, source_meta.is_dir(), n))
        };
        match copy_new(source, &destination) {
            Ok(()) => {
                return Ok(if n == 0 {
                    json!({"ok":1,"action":"copied"})
                } else {
                    json!({"ok":1,"action":"kept_both","newName":destination.file_name().unwrap().to_string_lossy()})
                })
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Copy {}: {e}", source.display())),
        }
    }
    Err("Too many copy name collisions".into())
}

fn transfer_target(
    source: &Path,
    destination_dir: &Path,
    operation: &str,
) -> Result<(Metadata, PathBuf, PathBuf, PathBuf), String> {
    let source_meta =
        fs::symlink_metadata(source).map_err(|e| format!("Source {}: {e}", source.display()))?;
    let name = source
        .file_name()
        .ok_or_else(|| format!("Cannot {operation} a filesystem root"))?;
    let parent =
        fs::canonicalize(destination_dir).map_err(|e| format!("Destination directory: {e}"))?;
    if !parent.is_dir() {
        return Err("Destination must be a directory".into());
    }
    let original = parent.join(name);
    let source_parent = fs::canonicalize(
        source
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )
    .map_err(|e| e.to_string())?;
    if source_parent.join(name) == original {
        return Err(format!("Cannot {operation} a path onto itself"));
    }
    if source_meta.is_dir() {
        let resolved = fs::canonicalize(source).map_err(|e| e.to_string())?;
        if parent.starts_with(&resolved) {
            return Err(format!(
                "Cannot {operation} a directory inside itself or a descendant"
            ));
        }
    }
    if let Ok(meta) = fs::symlink_metadata(&original) {
        if source_meta.dev() == meta.dev() && source_meta.ino() == meta.ino() {
            return Err("Source and destination refer to the same file".into());
        }
    }
    Ok((source_meta, source_parent, parent, original))
}

fn move_to(source: &Path, destination_dir: &Path) -> Result<Value, String> {
    let (metadata, source_parent, parent, _) = transfer_target(source, destination_dir, "move")?;
    let name = source.file_name().ok_or("Cannot move a filesystem root")?;
    // Directory descriptors keep the operation attached to the selected parent
    // directories; renameat2 atomically moves the entry, including a symlink itself.
    let flags =
        rustix::fs::OFlags::PATH | rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::CLOEXEC;
    let source_dir = rustix::fs::open(&source_parent, flags, rustix::fs::Mode::empty())
        .map_err(|e| format!("Open source parent: {e}"))?;
    let destination_dir = rustix::fs::open(&parent, flags, rustix::fs::Mode::empty())
        .map_err(|e| format!("Open destination directory: {e}"))?;
    for n in 0..10_000 {
        let destination_name = if n == 0 {
            name.to_os_string()
        } else {
            duplicate_name(name, metadata.is_dir(), n)
        };
        match rustix::fs::renameat_with(&source_dir, name, &destination_dir, &destination_name, rustix::fs::RenameFlags::NOREPLACE) {
            Ok(()) => {
                return Ok(if n == 0 {
                    json!({"ok":1,"action":"moved"})
                } else {
                    json!({"ok":1,"action":"kept_both","newName":destination_name.to_string_lossy()})
                })
            }
            Err(rustix::io::Errno::EXIST) => continue,
            Err(rustix::io::Errno::XDEV) => return Err("Moving between different filesystems is not supported in this first version. The source was left unchanged. Copy it, verify the copy, then move the original to Trash manually.".into()),
            Err(e) => return Err(format!("Move {} failed; no copy/delete fallback was attempted: {e}", source.display())),
        }
    }
    Err("Too many move name collisions; the source was left unchanged".into())
}

fn duplicate_name(name: &std::ffi::OsStr, is_dir: bool, n: usize) -> std::ffi::OsString {
    let path = Path::new(name);
    let stem = if is_dir {
        name
    } else {
        path.file_stem().unwrap_or(name)
    };
    let mut result = stem.to_os_string();
    result.push(format!(" ({n})"));
    if !is_dir {
        if let Some(ext) = path.extension() {
            result.push(".");
            result.push(ext);
        }
    }
    result
}

fn copy_new(source: &Path, destination: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(source)?;
    if meta.file_type().is_symlink() {
        return std::os::unix::fs::symlink(fs::read_link(source)?, destination);
    }
    if meta.is_dir() {
        fs::create_dir(destination)?;
        let copied = (|| {
            for item in fs::read_dir(source)? {
                let item = item?;
                copy_new(&item.path(), &destination.join(item.file_name()))?;
            }
            fs::set_permissions(destination, meta.permissions())
        })();
        // Collisions below our exclusively reserved root are copy errors.
        if let Err(error) = copied {
            cleanup_new_tree(destination).map_err(|cleanup| {
                io::Error::other(format!(
                    "{error}; partial copy remains at {}: cleanup failed: {cleanup}",
                    destination.display()
                ))
            })?;
            return Err(io::Error::new(
                if error.kind() == io::ErrorKind::AlreadyExists {
                    io::ErrorKind::Other
                } else {
                    error.kind()
                },
                error,
            ));
        }
        return Ok(());
    }
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Only regular files, directories and symlinks can be copied",
        ));
    }
    let mut input = OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(source)?;
    if !input.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Source changed type during copy",
        ));
    }
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(destination)?;
    let copied = (|| {
        io::copy(&mut input, &mut output)?;
        output.set_permissions(meta.permissions())?;
        output.sync_all()
    })();
    if let Err(error) = &copied {
        fs::remove_file(destination).map_err(|cleanup| {
            io::Error::other(format!(
                "{error}; partial file remains at {}: cleanup failed: {cleanup}",
                destination.display()
            ))
        })?;
    }
    copied
}

// Used exclusively for a destination this copy operation created. Restore owner
// access before rollback because already copied subdirectories may be read-only.
fn cleanup_new_tree(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_dir() {
        fs::set_permissions(path, fs::Permissions::from_mode(metadata.mode() | 0o700))?;
        for entry in fs::read_dir(path)? {
            cleanup_new_tree(&entry?.path())?;
        }
        fs::remove_dir(path)
    } else {
        fs::remove_file(path)
    }
}

fn rename(source: &Path, name: &str) -> Result<Value, String> {
    let mut parts = Path::new(name).components();
    if !matches!(parts.next(), Some(Component::Normal(_)))
        || parts.next().is_some()
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name == "."
        || name == ".."
    {
        return Err("New name must be a single filename".into());
    }
    fs::symlink_metadata(source).map_err(|e| e.to_string())?;
    let destination = source.with_file_name(name);
    if destination == source {
        return Ok(json!({"ok":1}));
    }
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        source,
        rustix::fs::CWD,
        &destination,
        rustix::fs::RenameFlags::NOREPLACE,
    )
    .map_err(|e| format!("Rename refused (existing paths are never replaced): {e}"))?;
    Ok(json!({"ok":1}))
}

fn absolute_existing(path: &str) -> Result<PathBuf, String> {
    let p = Path::new(path);
    fs::metadata(p).map_err(|e| e.to_string())?;
    if p.is_absolute() {
        Ok(p.to_path_buf())
    } else {
        Ok(std::env::current_dir().map_err(|e| e.to_string())?.join(p))
    }
}

pub(crate) fn run(command: &mut Command) -> Result<String, String> {
    let output = command
        .output()
        .map_err(|e| format!("Could not run {:?}: {e}", command.get_program()))?;
    if !output.status.success() {
        return Err(format!(
            "{:?} exited {}: {}",
            command.get_program(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn open_terminal(path: &str) -> Result<Value, String> {
    let path = absolute_existing(path)?;
    if !path.is_dir() {
        return Err("Terminal location must be a directory".into());
    }
    for (program, flag) in [
        ("kitty", "--directory"),
        ("konsole", "--workdir"),
        ("gnome-terminal", "--working-directory"),
        ("xfce4-terminal", "--working-directory"),
        ("mate-terminal", "--working-directory"),
    ] {
        match Command::new(program)
            .arg(flag)
            .arg(&path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(mut child) => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return Ok(json!({"ok":1}));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("Launch terminal: {e}")),
        }
    }
    Err("No supported terminal executable is installed".into())
}

fn valid_desktop(id: &str) -> Result<(), String> {
    if !id.ends_with(".desktop")
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        || id.starts_with('-')
    {
        return Err("Invalid desktop application ID".into());
    }
    Ok(())
}
fn apps_for_file(core: &ExplorerCore, path: &str) -> Result<Value, String> {
    let path = absolute_existing(path)?;
    let mime = run(Command::new("xdg-mime")
        .args(["query", "filetype"])
        .arg(path))?;
    if mime.is_empty() {
        return Ok(json!([]));
    }
    let default = run(Command::new("xdg-mime").args(["query", "default", &mime]))?;
    let associations = run(Command::new("gio").args(["mime", &mime]))?;
    let mut ids = vec![default.clone()];
    ids.extend(
        associations
            .lines()
            .filter(|l| l.starts_with(char::is_whitespace))
            .map(str::trim)
            .filter(|l| l.ends_with(".desktop"))
            .map(str::to_owned),
    );
    let mut seen = HashSet::new();
    let mut apps = Vec::new();
    let mut dirs = vec![core.home_dir.join(".local/share/applications")];
    dirs.extend(
        [
            "/usr/local/share/applications",
            "/usr/share/applications",
            "/var/lib/flatpak/exports/share/applications",
            "/var/lib/snapd/desktop/applications",
        ]
        .map(PathBuf::from),
    );
    for desktop in ids {
        if valid_desktop(&desktop).is_err() || !seen.insert(desktop.clone()) {
            continue;
        }
        let content = dirs
            .iter()
            .find_map(|dir| fs::read_to_string(dir.join(&desktop)).ok())
            .unwrap_or_default();
        let property = |key: &str| {
            content
                .lines()
                .find_map(|line| line.strip_prefix(key))
                .unwrap_or("")
                .to_owned()
        };
        let mut name = property("Name=");
        if name.is_empty() {
            name = desktop.trim_end_matches(".desktop").to_owned();
        }
        apps.push(json!({"name":name,"desktop":desktop,"exec":property("Exec="),"isDefault":desktop==default}));
    }
    Ok(json!(apps))
}

fn mounted() -> Result<Value, String> {
    let base = PathBuf::from(format!(
        "/run/user/{}/gvfs",
        rustix::process::getuid().as_raw()
    ));
    let entries = match fs::read_dir(&base) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(json!([])),
        Err(e) => return Err(e.to_string()),
    };
    let mut result = Vec::new();
    for e in entries {
        let e = e.map_err(|e| e.to_string())?;
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with("smb-share:") || name.starts_with("nfs:") {
            result.push(json!({"name":name,"path":e.path()}));
        }
    }
    Ok(json!(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn core(root: &Path) -> ExplorerCore {
        ExplorerCore::with_dirs(root.join("home"), root.join("config"), root.join("cache")).unwrap()
    }
    #[test]
    fn metadata_and_pagination_keep_the_renderer_contract() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let app = core(root);
        fs::write(root.join("b.txt"), "hello").unwrap();
        fs::write(root.join("a.jpg"), "not really jpeg").unwrap();
        fs::write(root.join(".hidden"), "x").unwrap();
        let stat = app.call("stat", json!([root.join("b.txt")])).unwrap();
        assert_eq!(stat["ok"], 1);
        assert_eq!(stat["stats"]["size"], 5);
        assert_eq!(stat["stats"]["isDirectory"], false);
        assert!(stat["stats"]["modified"].as_str().unwrap().contains('T'));
        assert!(app.call("stat", json!([root.join("missing")])).is_err());
        let result = app.call("readdirPaged", json!([root, 0, 1])).unwrap();
        assert_eq!(result["entries"][0]["name"], "a.jpg");
        assert_eq!(result["entries"][0]["isImage"], true);
        assert_eq!(result["total"], 4);
        assert_eq!(result["hasMore"], true);
        assert!(result["entries"][0]["modifiedMs"].is_u64());
        let end = app.call("readdirPaged", json!([root, 999, 10])).unwrap();
        assert_eq!(end["entries"], json!([]));
        assert_eq!(end["hasMore"], false);
    }
    #[test]
    fn collisions_keep_both_and_never_replace() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let src = root.join("source");
        let dst = root.join("destination");
        fs::create_dir(&src).unwrap();
        fs::create_dir(&dst).unwrap();
        fs::write(src.join("report.txt"), "new").unwrap();
        fs::write(dst.join("report.txt"), "old").unwrap();
        for n in 1..=2 {
            let r = copy(&src.join("report.txt"), &dst, false).unwrap();
            assert_eq!(r["action"], "kept_both");
            assert_eq!(r["newName"], format!("report ({n}).txt"));
        }
        assert_eq!(fs::read_to_string(dst.join("report.txt")).unwrap(), "old");
        assert_eq!(
            fs::read_to_string(dst.join("report (2).txt")).unwrap(),
            "new"
        );
        assert!(copy(&src.join("report.txt"), &src, false).is_err());
        fs::hard_link(src.join("report.txt"), dst.join("same.txt")).unwrap();
        fs::hard_link(src.join("report.txt"), src.join("same.txt")).unwrap();
        assert!(copy(&src.join("same.txt"), &dst, false).is_err());
    }
    #[test]
    fn directories_reject_descendants_and_symlinks_are_preserved() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let src = root.join("tree");
        let dst = root.join("out");
        fs::create_dir_all(src.join("inner")).unwrap();
        fs::create_dir(&dst).unwrap();
        fs::write(src.join("inner/file"), "content").unwrap();
        std::os::unix::fs::symlink("..", src.join("inner/parent-link")).unwrap();
        std::os::unix::fs::symlink("/does/not/exist", src.join("broken")).unwrap();
        assert!(copy(&src, &src.join("inner"), false).is_err());
        std::os::unix::fs::symlink(src.join("inner"), root.join("alias")).unwrap();
        assert!(copy(&src, &root.join("alias"), false).is_err());
        assert!(copy(&src, &dst, true).is_err());
        assert_eq!(copy(&src, &dst, false).unwrap()["action"], "copied");
        assert_eq!(
            fs::read_link(dst.join("tree/inner/parent-link")).unwrap(),
            Path::new("..")
        );
        assert_eq!(
            fs::read_link(dst.join("tree/broken")).unwrap(),
            Path::new("/does/not/exist")
        );
        assert_eq!(
            fs::read_to_string(dst.join("tree/inner/file")).unwrap(),
            "content"
        );
    }
    #[test]
    fn rename_validates_names_and_atomically_refuses_clobber() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let src = root.join("a");
        fs::write(&src, "a").unwrap();
        fs::write(root.join("b"), "b").unwrap();
        for name in ["../escape", "nested/name", ".", "..", "", "bad\\name"] {
            assert!(rename(&src, name).is_err(), "{name}");
        }
        assert!(rename(&src, "b").is_err());
        assert_eq!(fs::read_to_string(root.join("b")).unwrap(), "b");
        assert!(rename(&src, "a").is_ok());
        rename(&src, "renamed").unwrap();
        assert!(!src.exists());
        assert_eq!(fs::read_to_string(root.join("renamed")).unwrap(), "a");
    }
    #[test]
    fn special_files_fail_without_partial_destination() {
        use std::os::unix::net::UnixListener;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let src = root.join("tree");
        let dst = root.join("out");
        fs::create_dir(&src).unwrap();
        fs::create_dir(&dst).unwrap();
        let _socket = UnixListener::bind(src.join("socket")).unwrap();
        assert!(copy(&src, &dst, false).is_err());
        assert!(!dst.join("tree").exists());
    }
    #[test]
    fn concurrent_copies_reserve_unique_names() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        let destination = temp.path().join("destination");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&destination).unwrap();
        let source = source.join("report.txt");
        fs::write(&source, "same bytes").unwrap();
        let threads = (0..8)
            .map(|_| {
                let source = source.clone();
                let destination = destination.clone();
                std::thread::spawn(move || copy(&source, &destination, false).unwrap())
            })
            .collect::<Vec<_>>();
        for thread in threads {
            assert_eq!(thread.join().unwrap()["ok"], 1);
        }
        assert_eq!(fs::read_dir(&destination).unwrap().count(), 8);
        for entry in fs::read_dir(destination).unwrap() {
            assert_eq!(
                fs::read_to_string(entry.unwrap().path()).unwrap(),
                "same bytes"
            );
        }
    }
    #[test]
    fn failed_copy_rollback_can_remove_readonly_copied_directories() {
        let temp = tempfile::tempdir().unwrap();
        let partial = temp.path().join("partial");
        fs::create_dir_all(partial.join("locked")).unwrap();
        fs::write(partial.join("locked/file"), "partial bytes").unwrap();
        fs::set_permissions(partial.join("locked"), fs::Permissions::from_mode(0o500)).unwrap();
        cleanup_new_tree(&partial).unwrap();
        assert!(!partial.exists());
    }
    #[test]
    fn broken_links_remain_visible_and_delete_is_not_faked() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let app = core(root);
        let link = root.join("broken");
        std::os::unix::fs::symlink("/missing", &link).unwrap();
        let entries = read_dir(root, None).unwrap();
        let value = entries["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["name"] == "broken")
            .unwrap();
        assert_eq!(value["stale"], true);
        assert!(app.call("permanentDelete", json!([[link]])).is_err());
        assert!(fs::symlink_metadata(&link).is_ok());
    }
    #[test]
    fn move_to_is_atomic_and_preserves_entries_and_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let destination = root.join("destination");
        fs::create_dir(&destination).unwrap();
        let source = root.join("file.txt");
        fs::write(&source, "atomic move").unwrap();
        let inode = fs::metadata(&source).unwrap().ino();
        let app = core(root);
        assert_eq!(
            app.call("moveTo", json!([source, destination])).unwrap(),
            json!({"ok":1,"action":"moved"})
        );
        assert!(!source.exists());
        assert_eq!(
            fs::metadata(destination.join("file.txt")).unwrap().ino(),
            inode
        );
        assert_eq!(
            fs::read_to_string(destination.join("file.txt")).unwrap(),
            "atomic move"
        );

        let tree = root.join("tree");
        fs::create_dir(&tree).unwrap();
        fs::write(tree.join("child"), "nested").unwrap();
        move_to(&tree, &destination).unwrap();
        assert!(!tree.exists());
        assert_eq!(
            fs::read_to_string(destination.join("tree/child")).unwrap(),
            "nested"
        );

        let link = root.join("broken-link");
        std::os::unix::fs::symlink("../missing-target", &link).unwrap();
        move_to(&link, &destination).unwrap();
        assert!(fs::symlink_metadata(&link).is_err());
        assert_eq!(
            fs::read_link(destination.join("broken-link")).unwrap(),
            Path::new("../missing-target")
        );
    }
    #[test]
    fn move_to_keeps_both_without_replacing_existing_files_or_links() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let source = root.join("report.txt");
        let destination = root.join("destination");
        fs::create_dir(&destination).unwrap();
        fs::write(&source, "new report").unwrap();
        fs::write(destination.join("report.txt"), "existing report").unwrap();
        std::os::unix::fs::symlink("/missing", destination.join("report (1).txt")).unwrap();
        assert_eq!(
            move_to(&source, &destination).unwrap(),
            json!({"ok":1,"action":"kept_both","newName":"report (2).txt"})
        );
        assert!(!source.exists());
        assert_eq!(
            fs::read_to_string(destination.join("report.txt")).unwrap(),
            "existing report"
        );
        assert_eq!(
            fs::read_link(destination.join("report (1).txt")).unwrap(),
            Path::new("/missing")
        );
        assert_eq!(
            fs::read_to_string(destination.join("report (2).txt")).unwrap(),
            "new report"
        );
    }
    #[test]
    fn move_to_rejects_self_and_descendants_including_directory_aliases() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let tree = root.join("tree");
        fs::create_dir_all(tree.join("inner")).unwrap();
        fs::write(tree.join("child"), "retain source").unwrap();
        assert!(move_to(&tree, root).unwrap_err().contains("itself"));
        assert!(move_to(&tree, &tree.join("inner"))
            .unwrap_err()
            .contains("descendant"));
        std::os::unix::fs::symlink(tree.join("inner"), root.join("alias")).unwrap();
        assert!(move_to(&tree, &root.join("alias")).is_err());
        assert_eq!(
            fs::read_to_string(tree.join("child")).unwrap(),
            "retain source"
        );
        assert!(tree.join("inner").is_dir());
    }
    #[test]
    fn move_to_failures_leave_source_untouched_including_cross_device() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let source = root.join("source.txt");
        fs::write(&source, "source bytes").unwrap();
        let inode = fs::metadata(&source).unwrap().ino();
        fs::write(root.join("not-a-directory"), "keep destination").unwrap();
        assert!(move_to(&source, &root.join("not-a-directory")).is_err());
        assert!(move_to(&source, &root.join("missing-directory")).is_err());
        assert_eq!(
            fs::read_to_string(root.join("not-a-directory")).unwrap(),
            "keep destination"
        );

        // Linux normally has tmpfs at /dev/shm. Exercise a real EXDEV whenever
        // that separate filesystem is available, without requiring a mount.
        if let Ok(other) = tempfile::tempdir_in("/dev/shm") {
            if fs::metadata(root).unwrap().dev() != fs::metadata(other.path()).unwrap().dev() {
                let error = move_to(&source, other.path()).unwrap_err();
                assert!(error.contains("different filesystems"), "{error}");
                assert!(error.contains("source was left unchanged"), "{error}");
                assert!(!other.path().join("source.txt").exists());
            }
        }
        assert_eq!(fs::read_to_string(&source).unwrap(), "source bytes");
        assert_eq!(fs::metadata(&source).unwrap().ino(), inode);
    }
}
