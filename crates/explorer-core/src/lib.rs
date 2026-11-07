//! Blocking, framework independent backend for Fluent Explorer.
//! Call from a worker thread; filesystem and desktop processes may block.
mod actions;
mod clipboard;
mod devices;
mod files;
mod history;
pub mod media;
mod network;
mod quick_preview;
pub mod search;
mod sshfs;
mod storage;
mod transfers;

use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

pub struct ExplorerCore {
    pub home_dir: PathBuf,
    pub config_dir: PathBuf,
    pub cache_dir: PathBuf,
    clipboard: Mutex<Value>,
    transfers: transfers::TransferManager,
    // Admission and unmount share this lock so an idle mount cannot become busy mid-unmount.
    network_lifecycle: Mutex<()>,
    history: Arc<history::History>,
}

impl ExplorerCore {
    pub fn new() -> Result<Self, String> {
        let home = dirs::home_dir().ok_or("La carpeta personal no está disponible")?;
        let config = dirs::config_dir()
            .ok_or("La carpeta de configuración no está disponible")?
            .join("fluent-explorer-tauri");
        let cache = dirs::cache_dir()
            .ok_or("La carpeta de caché no está disponible")?
            .join("fluent-explorer-tauri");
        Self::with_dirs(home, config, cache)
    }

    pub fn with_dirs(home: PathBuf, config: PathBuf, cache: PathBuf) -> Result<Self, String> {
        for dir in [&config, &cache] {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let history = Arc::new(history::History::default());
        Ok(Self {
            home_dir: home,
            config_dir: config,
            cache_dir: cache,
            clipboard: Mutex::new(json!({"paths":[],"action":"","scope":"app"})),
            transfers: transfers::TransferManager::with_history(history.clone()),
            network_lifecycle: Mutex::new(()),
            history,
        })
    }

    /// Arguments are the positional array used by the renderer's `window.api`.
    /// Operational errors remain errors, so adapters can render `{ok:0,error}`.
    pub fn call(&self, method: &str, args: Value) -> Result<Value, String> {
        let args = args
            .as_array()
            .ok_or("Los argumentos deben ser una lista")?;
        if method == "undoStatus" {
            return Ok(self.history.status());
        }
        if method == "bulkRenamePreview" {
            return actions::rename_plan(args.first().ok_or("Faltan opciones")?);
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
        // Exclusive admission also protects history/trash/USB from concurrent transfers.
        let _mutation = if matches!(
            method,
            "undo"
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
