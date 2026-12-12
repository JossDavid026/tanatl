use crate::{string_arg, ExplorerCore};
use chrono::{DateTime, Utc};
use gio::prelude::*;
use serde_json::{json, Value};
use std::os::unix::fs::MetadataExt;
#[path = "file_operations.rs"]
pub(crate) mod operations;
use std::{
    collections::HashSet,
    fs::{self, Metadata},
    path::{Component, Path, PathBuf},
    process::Command,
    time::SystemTime,
};

const IMAGES: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "bmp", "webp", "svg", "ico", "tif", "tiff", "avif", "heic", "heif",
];
pub(crate) const VIDEOS: &[&str] = &[
    "mp4", "avi", "mkv", "mov", "webm", "flv", "wmv", "m4v", "mpg", "mpeg", "3gp", "m2ts", "mts",
    "ogv", "vob",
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
        "folderEntries",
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
        "getAppsForFile",
        "openWith",
        "setDefaultApp",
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
            let page = (method == "readdirPaged").then_some((offset, limit));
            let hidden = args.get(5).and_then(Value::as_bool) == Some(true);
            let mut listing = read_dir(
                core,
                path,
                page,
                args.get(4).and_then(Value::as_u64),
                hidden,
            );
            // GVfs may publish the FUSE path before it can enumerate a freshly
            // reconnected subdirectory. Retry only that transient first page.
            if page.is_some() && offset == 0 && args.get(3).and_then(Value::as_bool) == Some(true) {
                use rustix::io::Errno;
                for delay_ms in [100, 250, 500, 1000, 1800] {
                    let transient = listing.as_ref().err().and_then(Errno::from_io_error);
                    if !matches!(
                        transient,
                        Some(Errno::IO | Errno::STALE | Errno::NOTCONN | Errno::AGAIN)
                    ) {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                    listing = read_dir(
                        core,
                        path,
                        page,
                        args.get(4).and_then(Value::as_u64),
                        hidden,
                    );
                }
            }
            listing.map_err(|e| e.to_string())
        }
        "folderEntries" => {
            let folder = Path::new(string_arg(args, 0)?);
            let names = args
                .get(1)
                .and_then(Value::as_array)
                .ok_or("Se esperaba una lista de nombres.")?;
            if !folder.is_absolute() || names.len() > 256 {
                return Err("Solicitud de actualización inválida.".into());
            }
            let mut entries = Vec::new();
            for name in names {
                let name = name.as_str().ok_or("Nombre inválido.")?;
                if name == "."
                    || name == ".."
                    || name.contains('/')
                    || name.is_empty()
                    || name.contains('\0')
                {
                    return Err("Se esperaba el nombre de un archivo de la carpeta.".into());
                }
                if let Some(item) = read_entry(&folder.join(name)).map_err(|e| e.to_string())? {
                    entries.push(item);
                }
            }
            Ok(json!({"ok":1,"entries":entries}))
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
        "trash" => move_to_trash(Path::new(string_arg(args, 0)?)),
        "permanentDelete" => operations::permanent_delete(core, args),
        "openFile" => {
            let p = absolute_existing(string_arg(args, 0)?)?;
            let mime = file_content_type(&p)?;
            if let Some(app) = gio::AppInfo::default_for_type(&mime, false) {
                launch_file(&app, &p)?;
            } else {
                run(Command::new("xdg-open").arg(p))?;
            }
            Ok(json!({"ok":1}))
        }
        "getAppsForFile" => apps_for_file(string_arg(args, 0)?),
        "openWith" | "setDefaultApp" => {
            let path = absolute_existing(string_arg(args, 0)?)?;
            let desktop = string_arg(args, 1)?;
            valid_desktop(desktop)?;
            let app = gio::DesktopAppInfo::new(desktop)
                .filter(|app| app.supports_files() || app.supports_uris())
                .ok_or("Esta aplicación ya no está disponible para abrir archivos.")?;
            if method == "setDefaultApp" {
                let mime = file_content_type(&path)?;
                app.set_as_default_for_type(&mime)
                    .map_err(|e| format!("No se pudo guardar la aplicación predeterminada: {e}"))?;
                if gio::AppInfo::default_for_type(&mime, false)
                    .and_then(|app| app.id())
                    .as_deref()
                    != Some(desktop)
                {
                    return Err("La configuración de este escritorio tiene prioridad para este tipo de archivo.".into());
                }
            } else {
                launch_file(app.upcast_ref(), &path)?;
            }
            Ok(json!({"ok":1}))
        }
        _ => unreachable!(),
    })())
}

fn move_to_trash(path: &Path) -> Result<Value, String> {
    // GVfs maps the FUSE path back to its SMB resource. The freedesktop trash
    // library only sees the shared FUSE mount and looks for its trash at the wrong root.
    let file = gio::File::for_path(path);
    if file.has_uri_scheme("smb") {
        if file.parent().is_none() {
            return Err(
                "No se puede enviar a la papelera la raíz de una carpeta compartida.".into(),
            );
        }
        fs::symlink_metadata(path).map_err(|e| e.to_string())?;
        match file.trash(gio::Cancellable::NONE) {
            Ok(()) => {}
            Err(error) if error.matches(gio::IOErrorEnum::NotSupported) => {
                return Ok(json!({
                    "ok":0,
                    "code":"trash-unavailable",
                    "error":"Este recurso SMB no admite la papelera de Tanatl."
                }));
            }
            Err(error) => return Err(error.to_string()),
        }
    } else {
        trash::delete(path).map_err(|e| e.to_string())?;
    }
    Ok(json!({"ok":1}))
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

fn read_entry(path: &Path) -> std::io::Result<Option<Value>> {
    match fs::metadata(path) {
        Ok(meta) => Ok(Some(entry(path, &meta))),
        Err(error) => match fs::symlink_metadata(path) {
            Ok(meta) => {
                let mut value = entry(path, &meta);
                value["stale"] = json!(true);
                value["metadataError"] = json!(error.to_string());
                Ok(Some(value))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        },
    }
}

// Keep only sorted names; page metadata is read on demand. The first page
// always takes a fresh snapshot, including on remote filesystems with coarse times.
#[derive(Default)]
pub(super) struct Listings {
    next_id: u64,
    snapshots: std::collections::VecDeque<ListSnapshot>,
}
struct ListSnapshot {
    id: u64,
    path: PathBuf,
    hidden: bool,
    names: std::sync::Arc<Vec<std::ffi::OsString>>,
    cost: usize,
    accessed: std::time::Instant,
}
impl Listings {
    fn page(
        &mut self,
        path: &Path,
        hidden: bool,
        id: Option<u64>,
    ) -> Option<(u64, std::sync::Arc<Vec<std::ffi::OsString>>)> {
        let index = self.snapshots.iter().rposition(|item| {
            item.path == path
                && item.hidden == hidden
                && id.is_none_or(|id| id == item.id)
                && item.accessed.elapsed().as_secs() < 120
        })?;
        let mut hit = self.snapshots.remove(index)?;
        hit.accessed = std::time::Instant::now();
        let result = (hit.id, hit.names.clone());
        self.snapshots.push_back(hit);
        Some(result)
    }
    fn remember(
        &mut self,
        path: &Path,
        hidden: bool,
        names: std::sync::Arc<Vec<std::ffi::OsString>>,
        budget: usize,
    ) -> Option<u64> {
        let cost = names
            .iter()
            .map(|n| n.len() + std::mem::size_of::<std::ffi::OsString>())
            .sum::<usize>();
        if cost > budget {
            return None;
        }
        self.snapshots
            .retain(|item| item.accessed.elapsed().as_secs() < 120);
        while self.snapshots.len() >= 16
            || self.snapshots.iter().map(|s| s.cost).sum::<usize>() + cost > budget
        {
            self.snapshots.pop_front();
        }
        self.next_id += 1;
        self.snapshots.push_back(ListSnapshot {
            id: self.next_id,
            path: path.to_owned(),
            hidden,
            names,
            cost,
            accessed: std::time::Instant::now(),
        });
        Some(self.next_id)
    }
}
fn read_dir(
    core: &ExplorerCore,
    path: &Path,
    page: Option<(usize, usize)>,
    id: Option<u64>,
    hidden: bool,
) -> std::io::Result<Value> {
    let cached = if page.is_some_and(|(offset, _)| offset > 0) {
        core.listings.lock().unwrap().page(path, hidden, id)
    } else {
        None
    };
    let (snapshot, names) = if let Some((id, names)) = cached {
        (Some(id), names)
    } else {
        if id.is_some() {
            return Ok(json!({"ok":0,"expired":true,"error":"El listado caducó."}));
        }
        let mut names = Vec::new();
        for entry in fs::read_dir(path)? {
            let name = entry?.file_name();
            if hidden || !name.as_encoded_bytes().starts_with(b".") {
                names.push(name)
            }
        }
        names.sort_unstable();
        let names = std::sync::Arc::new(names);
        let id = if page.is_some_and(|(_, limit)| names.len() > limit) {
            // Keep the existing snapshot capacity on small hardware. Evicting an
            // active long listing can force another full read and sort.
            let budget = core.resources.budget().cache.clamp(32, 64) * 1024 * 1024;
            core.listings
                .lock()
                .unwrap()
                .remember(path, hidden, names.clone(), budget)
        } else {
            None
        };
        (id, names)
    };
    let total = names.len();
    let (offset, limit) = page.unwrap_or((0, total));
    let entries = names
        .iter()
        .skip(offset)
        .take(limit)
        .filter_map(|name| read_entry(&path.join(name)).transpose())
        .collect::<std::io::Result<Vec<_>>>()?;
    let mut result = json!({"ok":1,"entries":entries});
    if page.is_some() {
        result["snapshot"] = json!(snapshot);
        result["total"] = json!(total);
        result["hasMore"] = json!(offset.saturating_add(limit) < total);
    }
    Ok(result)
}

fn quick_paths(core: &ExplorerCore) -> Value {
    let system_home = dirs::home_dir().as_ref() == Some(&core.home_dir);
    let resolve = |configured: Option<PathBuf>, names: &[&str]| {
        configured
            .filter(|path| system_home && path != &core.home_dir && path.is_dir())
            .or_else(|| {
                names
                    .iter()
                    .map(|name| core.home_dir.join(name))
                    .find(|path| path.is_dir())
            })
    };
    json!({
        "home":core.home_dir,
        "desktop":resolve(dirs::desktop_dir(), &["Desktop", "Escritorio"]),
        "documents":resolve(dirs::document_dir(), &["Documents", "Documentos"]),
        "downloads":resolve(dirs::download_dir(), &["Downloads", "Descargas"]),
        "music":resolve(dirs::audio_dir(), &["Music", "Música", "Musica"]),
        "pictures":resolve(dirs::picture_dir(), &["Pictures", "Imágenes", "Imagenes"]),
        "videos":resolve(dirs::video_dir(), &["Videos", "Vídeos"]),
        "trash":dirs::data_dir().unwrap_or_else(||core.home_dir.join(".local/share")).join("Trash/files")
    })
}

fn copy(source: &Path, destination_dir: &Path, files_only: bool) -> Result<Value, String> {
    let (metadata, source_parent, parent, _) = transfer_target(source, destination_dir, "copy")?;
    if files_only && metadata.is_dir() {
        return Err("Esta operación solo copia archivos, no carpetas".into());
    }
    let name = source
        .file_name()
        .ok_or("No se puede copiar la raíz de un sistema de archivos")?;
    operations::copy_or_move_across(&source_parent.join(name), &parent, false)
}

fn transfer_target(
    source: &Path,
    destination_dir: &Path,
    operation: &str,
) -> Result<(Metadata, PathBuf, PathBuf, PathBuf), String> {
    let operation = if operation == "copy" {
        "copiar"
    } else {
        "mover"
    };
    let source_meta = fs::symlink_metadata(source)
        .map_err(|e| format!("No se pudo leer el origen {}: {e}", source.display()))?;
    let name = source
        .file_name()
        .ok_or_else(|| format!("No se puede {operation} la raíz de un sistema de archivos"))?;
    let parent = fs::canonicalize(destination_dir)
        .map_err(|e| format!("No se pudo abrir la carpeta de destino: {e}"))?;
    if !parent.is_dir() {
        return Err("El destino debe ser una carpeta".into());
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
        return Err(format!("No se puede {operation} una ruta sobre sí misma"));
    }
    if source_meta.is_dir() {
        let resolved = fs::canonicalize(source).map_err(|e| e.to_string())?;
        if parent.starts_with(&resolved) {
            return Err(format!(
                "No se puede {operation} una carpeta dentro de sí misma o de una carpeta descendiente"
            ));
        }
    }
    if let Ok(meta) = fs::symlink_metadata(&original) {
        if source_meta.dev() == meta.dev() && source_meta.ino() == meta.ino() {
            return Err("El origen y el destino son el mismo archivo".into());
        }
    }
    Ok((source_meta, source_parent, parent, original))
}

fn move_to(source: &Path, destination_dir: &Path) -> Result<Value, String> {
    let (metadata, source_parent, parent, _) = transfer_target(source, destination_dir, "move")?;
    let name = source
        .file_name()
        .ok_or("No se puede mover la raíz de un sistema de archivos")?;
    // Directory descriptors keep the operation attached to the selected parent
    // directories; renameat2 atomically moves the entry, including a symlink itself.
    let flags =
        rustix::fs::OFlags::PATH | rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::CLOEXEC;
    let source_dir = rustix::fs::open(&source_parent, flags, rustix::fs::Mode::empty())
        .map_err(|e| format!("No se pudo abrir la carpeta de origen: {e}"))?;
    let destination_dir = rustix::fs::open(&parent, flags, rustix::fs::Mode::empty())
        .map_err(|e| format!("No se pudo abrir la carpeta de destino: {e}"))?;
    for n in 0..10_000 {
        let destination_name = if n == 0 {
            name.to_os_string()
        } else {
            duplicate_name(name, metadata.is_dir(), n)
        };
        match rustix::fs::renameat_with(
            &source_dir,
            name,
            &destination_dir,
            &destination_name,
            rustix::fs::RenameFlags::NOREPLACE,
        ) {
            Ok(()) => {
                return Ok(if n == 0 {
                    json!({"ok":1,"action":"moved"})
                } else {
                    json!({"ok":1,"action":"kept_both","newName":destination_name.to_string_lossy()})
                })
            }
            Err(rustix::io::Errno::EXIST) => continue,
            Err(rustix::io::Errno::XDEV) => {
                return operations::copy_or_move_across(&source_parent.join(name), &parent, true)
            }
            Err(e) => {
                return Err(format!(
                    "No se pudo mover {}; se conservó el origen: {e}",
                    source.display()
                ))
            }
        }
    }
    Err("Hay demasiados archivos con el mismo nombre; se conservó el origen".into())
}

pub(crate) fn duplicate_name(name: &std::ffi::OsStr, is_dir: bool, n: usize) -> std::ffi::OsString {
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
        return Err("El nuevo nombre debe ser un solo nombre de archivo".into());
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
    .map_err(|e| {
        format!("No se pudo cambiar el nombre (no se reemplazan archivos existentes): {e}")
    })?;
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
        .map_err(|e| format!("No se pudo ejecutar {:?}: {e}", command.get_program()))?;
    if !output.status.success() {
        return Err(format!(
            "{:?} terminó con estado {}: {}",
            command.get_program(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn valid_desktop(id: &str) -> Result<(), String> {
    if !id.ends_with(".desktop")
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        || id.starts_with('-')
    {
        return Err("El identificador de la aplicación no es válido".into());
    }
    Ok(())
}
fn file_content_type(path: &Path) -> Result<gio::glib::GString, String> {
    gio::File::for_path(path)
        .query_info(
            "standard::content-type",
            gio::FileQueryInfoFlags::NONE,
            gio::Cancellable::NONE,
        )
        .map_err(|e| format!("No se pudo identificar el tipo de archivo: {e}"))?
        .content_type()
        .ok_or_else(|| "No se pudo identificar el tipo de archivo.".into())
}

fn launch_file(app: &gio::AppInfo, path: &Path) -> Result<(), String> {
    app.launch(&[gio::File::for_path(path)], gio::AppLaunchContext::NONE)
        .map_err(|e| format!("No se pudo abrir con {}: {e}", app.display_name()))
}

fn apps_for_file(path: &str) -> Result<Value, String> {
    let path = absolute_existing(path)?;
    let mime = file_content_type(&path)?;
    let default = gio::AppInfo::default_for_type(&mime, false);
    let default_id = default.as_ref().and_then(|app| app.id());
    let mut seen = HashSet::new();
    let mut apps = Vec::new();
    let mut add = |app: gio::AppInfo, associated: bool| {
        let Some(id) = app.id() else { return };
        if valid_desktop(&id).is_err()
            || (!app.supports_files() && !app.supports_uris())
            || (!associated && !app.should_show())
            || !seen.insert(id.clone())
        {
            return;
        }
        apps.push(json!({
            "name": app.display_name().as_str(),
            "desktop": id.as_str(),
            "isDefault": Some(&id) == default_id.as_ref(),
            "associated": associated,
        }));
    };
    for app in default.into_iter().chain(gio::AppInfo::all_for_type(&mime)) {
        add(app, true);
    }
    let mut installed = gio::AppInfo::all();
    installed.sort_by_cached_key(|app| app.display_name().to_lowercase());
    for app in installed {
        add(app, false);
    }
    Ok(json!({
        "ok": 1,
        "mime": mime.as_str(),
        "description": gio::content_type_get_description(&mime).as_str(),
        "apps": apps,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    fn core(root: &Path) -> ExplorerCore {
        ExplorerCore::with_dirs(root.join("home"), root.join("config"), root.join("cache")).unwrap()
    }
    #[test]
    fn concurrent_pagers_keep_their_own_sorted_names() {
        let temp = tempfile::tempdir().unwrap();
        let app = core(temp.path());
        let dir = temp.path().join("list");
        fs::create_dir(&dir).unwrap();
        for name in ["b", "c", "d"] {
            fs::write(dir.join(name), name).unwrap();
        }
        let first = read_dir(&app, &dir, Some((0, 1)), None, false).unwrap();
        fs::write(dir.join("a"), "new").unwrap();
        let second = read_dir(&app, &dir, Some((0, 1)), None, false).unwrap();
        for (snapshot, name) in [(first, "c"), (second, "b")] {
            let page = read_dir(
                &app,
                &dir,
                Some((1, 1)),
                snapshot["snapshot"].as_u64(),
                false,
            )
            .unwrap();
            assert_eq!(page["entries"][0]["name"], name);
        }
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
    fn hidden_files_are_listed_only_on_request() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let app = core(root);
        fs::write(root.join("visible.txt"), "x").unwrap();
        fs::write(root.join(".bashrc"), "x").unwrap();
        let names = |listing: Value| -> Vec<String> {
            listing["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|entry| entry["name"].as_str().unwrap().to_owned())
                .collect()
        };
        let plain = names(app.call("readdirPaged", json!([root, 0, 100])).unwrap());
        assert!(!plain.contains(&".bashrc".to_owned()));
        let shown = names(
            app.call("readdirPaged", json!([root, 0, 100, false, null, true]))
                .unwrap(),
        );
        assert!(shown.contains(&".bashrc".to_owned()));
        assert!(shown.contains(&"visible.txt".to_owned()));
        let changed = app
            .call("folderEntries", json!([root, [".bashrc"]]))
            .unwrap();
        assert_eq!(changed["entries"][0]["name"], ".bashrc");
        for name in [".", "..", "a/b", ""] {
            assert!(app.call("folderEntries", json!([root, [name]])).is_err());
        }
    }
    #[test]
    fn listing_snapshots_do_not_mix_hidden_and_plain_pages() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let app = core(root);
        for n in 0..4 {
            fs::write(root.join(format!(".h{n}")), "x").unwrap();
            fs::write(root.join(format!("v{n}")), "x").unwrap();
        }
        app.call("readdirPaged", json!([root, 0, 2, false, null, true]))
            .unwrap();
        let rest = app.call("readdirPaged", json!([root, 2, 10])).unwrap();
        assert!(rest["entries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| !entry["name"].as_str().unwrap().starts_with('.')));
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
        operations::cleanup_owned_tree(&partial).unwrap();
        assert!(!partial.exists());
    }
    #[test]
    fn broken_links_remain_visible_and_delete_requires_confirmation() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let app = core(root);
        let link = root.join("broken");
        std::os::unix::fs::symlink("/missing", &link).unwrap();
        let entries = read_dir(&app, root, None, None, false).unwrap();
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
        assert!(move_to(&tree, root).unwrap_err().contains("sí misma"));
        assert!(move_to(&tree, &tree.join("inner"))
            .unwrap_err()
            .contains("descendiente"));
        std::os::unix::fs::symlink(tree.join("inner"), root.join("alias")).unwrap();
        assert!(move_to(&tree, &root.join("alias")).is_err());
        assert_eq!(
            fs::read_to_string(tree.join("child")).unwrap(),
            "retain source"
        );
        assert!(tree.join("inner").is_dir());
    }
    #[test]
    fn move_to_failures_leave_source_untouched() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source.txt");
        fs::write(&source, "source bytes").unwrap();
        fs::write(temp.path().join("not-a-directory"), "keep destination").unwrap();
        assert!(move_to(&source, &temp.path().join("not-a-directory")).is_err());
        assert!(move_to(&source, &temp.path().join("missing-directory")).is_err());
        assert_eq!(fs::read_to_string(&source).unwrap(), "source bytes");
        assert_eq!(
            fs::read_to_string(temp.path().join("not-a-directory")).unwrap(),
            "keep destination"
        );
    }
}
