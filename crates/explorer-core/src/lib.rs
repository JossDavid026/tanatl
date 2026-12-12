//! Blocking, framework independent backend for Tanatl (formerly Fluent Explorer).
//! Call from a worker thread; filesystem and desktop processes may block.
mod actions;
pub mod analysis;
pub mod automation;
mod clipboard;
mod cloud;
pub mod connections;
pub mod conversion;
mod desktop_tools;
mod devices;
mod drives;
mod files;
pub mod folder_index;
pub mod git;
mod history;
pub mod intelligence;
mod local_command;
pub mod media;
mod network;
mod network_keys;
mod network_servers;
mod partial_copy;
pub mod performance;
pub mod portable;
mod quick_preview;
pub mod search;
mod sshfs;
mod storage;
mod tool_registry;
mod transfers;
pub mod visual_compare;
mod zip_photos;

use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// Carpeta propia dentro de ~/.config y ~/.cache.
pub const APP_DIR: &str = "tanatl";
/// Nombre anterior (Fluent Explorer, hasta 0.5.x).
pub const LEGACY_APP_DIR: &str = "fluent-explorer-tauri";

pub struct ExplorerCore {
    pub home_dir: PathBuf,
    pub config_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub resources: performance::Resources,
    monitor: Mutex<Option<(std::time::Instant, Value)>>,
    git: git::State,
    settings_write: Mutex<()>,
    index_writes: Mutex<()>,
    tool_preferences: Mutex<()>,
    automation_previews: Mutex<std::collections::VecDeque<automation::Preview>>,
    listings: Mutex<files::Listings>,
    clipboard: Mutex<Value>,
    servers: network_servers::State,
    cloud: cloud::State,
    transfers: transfers::TransferManager,
    // Admission and unmount share this lock so an idle mount cannot become busy mid-unmount.
    network_lifecycle: Mutex<()>,
    history: Arc<history::History>,
}

impl ExplorerCore {
    pub fn new() -> Result<Self, String> {
        let home = dirs::home_dir().ok_or("La carpeta personal no está disponible")?;
        let config =
            app_dir(&dirs::config_dir().ok_or("La carpeta de configuración no está disponible")?);
        let cache = app_dir(&dirs::cache_dir().ok_or("La carpeta de caché no está disponible")?);
        Self::with_dirs(home, config, cache)
    }

    pub fn with_dirs(home: PathBuf, config: PathBuf, cache: PathBuf) -> Result<Self, String> {
        for dir in [&config, &cache] {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let history = Arc::new(history::History::default());
        let transfers =
            transfers::TransferManager::open(history.clone(), Some(config.join("transfers")))?;
        let resources = performance::Resources::default();
        resources.watch_transfer(transfers.activity());
        if let Ok(settings) = storage::load(&config, "settings", Value::Null) {
            resources.configure(&settings);
        }
        Ok(Self {
            resources,
            git: Default::default(),
            settings_write: Default::default(),
            monitor: Default::default(),
            home_dir: home,
            config_dir: config,
            cache_dir: cache,
            index_writes: Default::default(),
            tool_preferences: Default::default(),
            automation_previews: Default::default(),
            listings: Default::default(),
            clipboard: Mutex::new(json!({"paths":[],"action":"","scope":"app"})),
            servers: Default::default(),
            cloud: Default::default(),
            transfers,
            network_lifecycle: Mutex::new(()),
            history,
        })
    }

    pub fn mount_network_at_login(&self) -> Result<(), String> {
        network_servers::login(self)
    }

    /// Arguments are the positional array used by the renderer's `window.api`.
    /// Operational errors remain errors, so adapters can render `{ok:0,error}`.
    pub fn call(&self, method: &str, args: Value) -> Result<Value, String> {
        let args = args
            .as_array()
            .ok_or("Los argumentos deben ser una lista")?;
        if method == "resourcePolicy" {
            return Ok(self.resources.describe(
                args.first()
                    .and_then(Value::as_str)
                    .map(Path::new)
                    .unwrap_or(&self.home_dir),
            ));
        }
        if let Some(result) = automation::call(self, method, args) {
            return result;
        }
        if let Some(result) = tool_registry::call(self, method, args) {
            return result;
        }
        if let Some(result) = desktop_tools::call(self, method, args) {
            return result;
        }
        if let Some(result) = cloud::call(self, method, args) {
            return result;
        }
        if let Some(result) = network_servers::call(self, method, args) {
            return result;
        }
        if let Some(result) = network_keys::call(self, method, args) {
            return result;
        }
        if method == "undoStatus" {
            return Ok(self.history.status());
        }
        if method == "bulkRenamePreview" {
            return actions::rename_plan(args.first().ok_or("Faltan opciones")?);
        }
        if matches!(method, "zipPhotoList" | "zipPhotoPreview") {
            let _permit = if method == "zipPhotoPreview" {
                Some(self.resources.acquire(
                    performance::Priority::Interactive,
                    &[Path::new(string_arg(args, 0)?)],
                    None,
                )?)
            } else {
                None
            };
            return zip_photos::call(method, args);
        }
        if method == "archive" {
            return actions::archive(args);
        }
        if method == "trashList" {
            return actions::trash_call(method, args);
        }
        if method == "deviceList" {
            return devices::call(method, args);
        }
        if method == "folderSpace" {
            let path = args.first().and_then(Value::as_str).unwrap_or_default();
            return drives::folder_space(path);
        }
        if method == "computerDrives" {
            return drives::list();
        }
        // Exclusive admission also protects history/trash/USB from concurrent transfers.
        let _mutation = if matches!(
            method,
            "undo"
                | "zipPhotoExtract"
                | "bulkRename"
                | "rename"
                | "smartRename"
                | "trash"
                | "permanentDelete"
                | "trashRestore"
                | "trashEmpty"
                | "deviceMount"
                | "deviceUnmount"
                | "deviceEject"
        ) {
            let guard = self
                .network_lifecycle
                .lock()
                .map_err(|_| "No se pudo bloquear la operación")?;
            if self.transfers.uses_path(std::path::Path::new("/")) {
                return Err(
                    "Espera a que terminen o cancela las transferencias antes de esta operación"
                        .into(),
                );
            }
            Some(guard)
        } else {
            None
        };
        match method {
            "undo" => return self.history.undo(),
            "zipPhotoExtract" => return zip_photos::call(method, args),
            "bulkRename" => {
                return actions::rename_batch(&self.history, args.first().ok_or("Faltan opciones")?)
            }
            "trashRestore" | "trashEmpty" => return actions::trash_call(method, args),
            "deviceMount" | "deviceUnmount" | "deviceEject" => return devices::call(method, args),
            _ => (),
        }
        if method == "transferStart" || method == "transferRetry" {
            let _guard = self
                .network_lifecycle
                .lock()
                .map_err(|_| "No se pudo iniciar la transferencia.")?;
            let guarded = if method == "transferStart" {
                let opts = args.first().ok_or("Falta la transferencia.")?;
                if let Some(root) = opts.get("networkMount") {
                    if opts["action"] != "copy" {
                        return Err("Al soltar en Red sólo se permite copiar.".into());
                    }
                    Some((
                        PathBuf::from(root.as_str().ok_or("Montaje inválido.")?),
                        PathBuf::from(opts["destination"].as_str().ok_or("Destino inválido.")?),
                    ))
                } else {
                    None
                }
            } else {
                self.transfers
                    .retry_network_destination(string_arg(args, 0)?)
            };
            if let Some((root, dest)) = guarded {
                if !root.is_absolute() || !dest.starts_with(&root) {
                    return Err("El destino debe estar dentro de la carpeta de red.".into());
                }
                network_servers::require_mount(self, &root)?;
                if !std::fs::canonicalize(&dest).is_ok_and(|p| p.starts_with(&root)) {
                    return Err(
                        "La carpeta de destino ya no está disponible dentro del montaje.".into(),
                    );
                }
            }
            return self
                .transfers
                .call(method, args)
                .expect("transfer admission method");
        }
        if let Some(result) = self.transfers.call(method, args) {
            return result;
        }
        if method == "netUnmount" {
            let _guard = self
                .network_lifecycle
                .lock()
                .map_err(|_| "No se pudo desconectar la carpeta.")?;
            let options = args.first().ok_or("Falta la carpeta de red.")?;
            let path = options
                .get("path")
                .and_then(Value::as_str)
                .filter(|path| !path.is_empty() && !path.contains('\0'))
                .ok_or("La ruta de red no es válida.")?;
            if self.transfers.uses_path(std::path::Path::new(path)) {
                return Ok(
                    json!({"ok":0,"code":"busy","error":"Esta carpeta está en uso por una transferencia. Espera a que termine o cancélala antes de desconectar."}),
                );
            }
            return Ok(
                if options.get("type").and_then(Value::as_str) == Some("sshfs") {
                    sshfs::unmount_path(self, path)
                } else {
                    network::unmount_path(path)
                },
            );
        }
        if method == "netStatus" {
            let mut mounts = sshfs::list_mounted(self);
            match network::mounted_snapshot() {
                Ok(system_mounts) => {
                    for mounted in system_mounts {
                        if !mounts
                            .iter()
                            .any(|existing| existing["path"] == mounted["path"])
                        {
                            mounts.push(mounted);
                        }
                    }
                    return Ok(json!({"ok":1,"mounts":mounts}));
                }
                Err(error) => return Ok(error),
            }
        }
        if method == "netListMounted" {
            let mut mounts = sshfs::list_mounted(self);
            for mounted in network::list_mounted() {
                if !mounts
                    .iter()
                    .any(|existing| existing["path"] == mounted["path"])
                {
                    mounts.push(mounted);
                }
            }
            return Ok(json!(mounts));
        }
        if let Some(result) = sshfs::call(self, method, args) {
            return result;
        }
        if let Some(result) = network::call(method, args) {
            return result;
        }
        if let Some(result) = files::call(self, method, args) {
            let mut result = result?;
            if matches!(method, "rename" | "smartRename") && result["ok"] == 1 {
                let source = PathBuf::from(string_arg(args, 0)?);
                let target = source.with_file_name(string_arg(args, 1)?);
                if source != target {
                    if let Err(warning) = self
                        .history
                        .record("Renombrar", vec![(Some(source), target)])
                    {
                        self.history.barrier();
                        result["metadataWarnings"] = json!([warning]);
                    }
                }
            }
            return Ok(result);
        }
        if let Some(result) = storage::call(self, method, args) {
            return result;
        }
        if let Some(result) = clipboard::call(self, method, args) {
            return result;
        }
        if let Some(result) = media::call(self, method, args) {
            return result;
        }
        if let Some(result) = quick_preview::call(self, method, args) {
            return result;
        }
        Err(format!("Operación no disponible: {method}"))
    }
}

/// Carpeta de la aplicación dentro de `base`, migrando la de Fluent Explorer.
///
/// Si solo existe la carpeta antigua, se renombra y en su lugar queda un enlace a la
/// nueva, para que rutas guardadas con el nombre viejo (montajes SSHFS, accesos)
/// sigan funcionando. Si hay algo montado dentro de ella (los montajes SSHFS viven
/// en la configuración y sobreviven al cierre) no se toca y se sigue usando.
pub fn app_dir(base: &Path) -> PathBuf {
    migrate_app_dir(base, &mounts_under, |from, to| std::fs::rename(from, to))
}

fn migrate_app_dir(
    base: &Path,
    has_mounts: &dyn Fn(&Path) -> bool,
    rename: impl Fn(&Path, &Path) -> std::io::Result<()>,
) -> PathBuf {
    let new = base.join(APP_DIR);
    let old = base.join(LEGACY_APP_DIR);
    if new.exists() || old.is_symlink() || !old.is_dir() {
        return new;
    }
    if has_mounts(&old) || rename(&old, &new).is_err() {
        return old;
    }
    // Sin el enlace solo se pierde la compatibilidad con rutas viejas; no es fatal.
    let _ = std::os::unix::fs::symlink(APP_DIR, &old);
    new
}

/// ¿Hay algún punto de montaje en `dir` o debajo? Lee /proc/self/mountinfo.
fn mounts_under(dir: &Path) -> bool {
    let Ok(info) = std::fs::read_to_string("/proc/self/mountinfo") else {
        return true; // sin poder comprobarlo, mejor no mover nada
    };
    info.lines()
        .filter_map(|line| line.split(' ').nth(4))
        .map(unescape_mountinfo)
        .any(|point| Path::new(&point).starts_with(dir))
}

/// mountinfo escapa espacio, tabulador, salto de línea y `\` como `\ooo` octal.
fn unescape_mountinfo(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 4 <= bytes.len() {
            let digits = std::str::from_utf8(&bytes[i + 1..i + 4]).unwrap_or("");
            if let Ok(code) = u8::from_str_radix(digits, 8) {
                out.push(code);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(crate) fn string_arg(args: &[Value], index: usize) -> Result<&str, String> {
    args.get(index)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && !s.contains('\0'))
        .ok_or_else(|| {
            format!("El argumento {index} debe ser un texto válido sin caracteres nulos")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_dir_migrates_legacy_folder_and_leaves_link() {
        let temp = tempfile::tempdir().unwrap();
        let old = temp.path().join(LEGACY_APP_DIR);
        std::fs::create_dir(&old).unwrap();
        std::fs::write(old.join("prefs.json"), "{}").unwrap();
        let dir = migrate_app_dir(temp.path(), &|_| false, |a, b| std::fs::rename(a, b));
        assert_eq!(dir, temp.path().join(APP_DIR));
        assert_eq!(
            std::fs::read_to_string(dir.join("prefs.json")).unwrap(),
            "{}"
        );
        assert!(old.is_symlink());
        assert_eq!(
            std::fs::read_to_string(old.join("prefs.json")).unwrap(),
            "{}"
        );
        // Una segunda vez ya no hay nada que mover.
        assert_eq!(
            migrate_app_dir(
                temp.path(),
                &|_| panic!("no debe revisar montajes"),
                |_, _| panic!()
            ),
            dir
        );
    }

    #[test]
    fn app_dir_keeps_legacy_folder_with_mounts_or_failed_rename() {
        let temp = tempfile::tempdir().unwrap();
        let old = temp.path().join(LEGACY_APP_DIR);
        std::fs::create_dir(&old).unwrap();
        assert_eq!(
            migrate_app_dir(temp.path(), &|_| true, |_, _| panic!()),
            old
        );
        let failed = migrate_app_dir(temp.path(), &|_| false, |_, _| {
            Err(std::io::Error::other("ocupado"))
        });
        assert_eq!(failed, old);
        assert!(old.is_dir() && !old.is_symlink());
        assert!(!temp.path().join(APP_DIR).exists());
    }

    #[test]
    fn app_dir_prefers_existing_new_folder_and_fresh_installs() {
        let temp = tempfile::tempdir().unwrap();
        assert_eq!(
            migrate_app_dir(temp.path(), &|_| panic!(), |_, _| panic!()),
            temp.path().join(APP_DIR)
        );
        std::fs::create_dir(temp.path().join(APP_DIR)).unwrap();
        std::fs::create_dir(temp.path().join(LEGACY_APP_DIR)).unwrap();
        assert_eq!(
            migrate_app_dir(temp.path(), &|_| panic!(), |_, _| panic!()),
            temp.path().join(APP_DIR)
        );
    }

    #[test]
    fn mountinfo_fields_are_unescaped() {
        assert_eq!(
            unescape_mountinfo("/home/a\\040b/x\\134y"),
            "/home/a b/x\\y"
        );
        assert_eq!(unescape_mountinfo("/plain"), "/plain");
        assert_eq!(unescape_mountinfo("/end\\04"), "/end\\04");
    }

    #[test]
    fn network_drop_cannot_fall_back_to_an_unmounted_directory() {
        let temp = tempfile::tempdir().unwrap();
        let core = ExplorerCore::with_dirs(
            temp.path().join("home"),
            temp.path().join("cfg"),
            temp.path().join("cache"),
        )
        .unwrap();
        let root = core.config_dir.join("sshfs/mounts/old");
        std::fs::create_dir_all(&root).unwrap();
        let source = temp.path().join("original.txt");
        std::fs::write(&source, "original").unwrap();
        for action in ["copy", "move"] {
            let options =
                json!({"networkMount":root,"destination":root,"sources":[source],"action":action});
            assert!(core.call("transferStart", json!([options])).is_err());
        }
        assert!(source.exists());
        assert!(!root.join("original.txt").exists());
        assert_eq!(
            core.call("transferList", json!([])).unwrap()["jobs"],
            json!([])
        );
    }

    #[test]
    fn network_disconnect_waits_for_transfer_cancellation() {
        let temp = tempfile::tempdir().unwrap();
        let app = ExplorerCore::with_dirs(
            temp.path().into(),
            temp.path().join("config"),
            temp.path().join("cache"),
        )
        .unwrap();
        let source = temp.path().join("example.txt");
        let destination = temp.path().join("mounted");
        std::fs::create_dir(&destination).unwrap();
        std::fs::write(&source, "source").unwrap();
        std::fs::write(destination.join("example.txt"), "destination").unwrap();
        let id = app
            .call(
                "transferStart",
                json!([{"sources":[source],"destination":destination,"action":"copy"}]),
            )
            .unwrap()["id"]
            .clone();
        let result = app
            .call("netUnmount", json!([{"path":destination,"type":"smb"}]))
            .unwrap();
        assert_eq!(result["code"], "busy");
        app.call("transferCancel", json!([id])).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            let list = app.call("transferList", json!([])).unwrap();
            if list["jobs"][0]["state"] == "cancelled" {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "Cancellation did not finish"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(std::fs::read_to_string(&source).unwrap(), "source");
        assert_eq!(
            std::fs::read_to_string(destination.join("example.txt")).unwrap(),
            "destination"
        );
        assert_ne!(
            app.call("netUnmount", json!([{"path":destination,"type":"smb"}]))
                .unwrap()["code"],
            "busy"
        );
    }

    #[test]
    fn state_persists_across_core_instances() {
        let temp = tempfile::tempdir().unwrap();
        let make = || {
            ExplorerCore::with_dirs(
                temp.path().join("home"),
                temp.path().join("config"),
                temp.path().join("cache"),
            )
            .unwrap()
        };
        let app = make();
        let session = json!({"panes":[{"path":"/tmp/session","history":["/tmp"]}]});
        assert_eq!(app.call("sessionLoad", json!([])).unwrap(), Value::Null);
        app.call("sessionSave", json!([session])).unwrap();
        app.call("saveCfg", json!(["settings", {"theme":"dark"}]))
            .unwrap();
        app.call(
            "memorySave",
            json!([{"favourites":["/tmp/starred"],"bookmarks":[]}]),
        )
        .unwrap();
        drop(app);
        let restored = make();
        assert_eq!(restored.call("sessionLoad", json!([])).unwrap(), session);
        assert_eq!(
            restored.call("loadCfg", json!(["settings", {}])).unwrap()["theme"],
            "dark"
        );
        let memory = restored.call("memoryLoad", json!([])).unwrap();
        assert_eq!(memory["version"], 1);
        assert_eq!(memory["favourites"], json!(["/tmp/starred"]));
        assert!(memory["lastSaved"].is_string());
    }

    #[test]
    fn invalid_bridge_arguments_and_unimplemented_operations_fail_explicitly() {
        let temp = tempfile::tempdir().unwrap();
        let app = ExplorerCore::with_dirs(
            temp.path().to_path_buf(),
            temp.path().join("config"),
            temp.path().join("cache"),
        )
        .unwrap();
        assert!(app.call("stat", json!({"path":"/tmp"})).is_err());
        assert!(app.call("stat", json!([])).is_err());
        assert!(app.call("stat", json!(["bad\0path"])).is_err());
        assert!(app.call("saveCfg", json!(["../../escape", {}])).is_err());
        assert!(app
            .call("notAnOperation", json!([]))
            .unwrap_err()
            .contains("Operación no disponible"));
    }
}
