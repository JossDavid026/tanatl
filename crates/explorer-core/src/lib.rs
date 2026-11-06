//! Blocking, framework independent backend for Fluent Explorer.
//! Call from a worker thread; filesystem and desktop processes may block.
mod clipboard;
mod files;
pub mod media;
mod network;
pub mod search;
mod sshfs;
mod storage;

use serde_json::{json, Value};
use std::{path::PathBuf, sync::Mutex};

pub struct ExplorerCore {
    pub home_dir: PathBuf,
    pub config_dir: PathBuf,
    pub cache_dir: PathBuf,
    clipboard: Mutex<Value>,
}

impl ExplorerCore {
    pub fn new() -> Result<Self, String> {
        let home = dirs::home_dir().ok_or("Home directory unavailable")?;
        let config = dirs::config_dir()
            .ok_or("Config directory unavailable")?
            .join("fluent-explorer-tauri");
        let cache = dirs::cache_dir()
            .ok_or("Cache directory unavailable")?
            .join("fluent-explorer-tauri");
        Self::with_dirs(home, config, cache)
    }

    pub fn with_dirs(home: PathBuf, config: PathBuf, cache: PathBuf) -> Result<Self, String> {
        for dir in [&config, &cache] {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        Ok(Self {
            home_dir: home,
            config_dir: config,
            cache_dir: cache,
            clipboard: Mutex::new(json!({"paths":[],"action":"","scope":"app"})),
        })
    }

    /// Arguments are the positional array used by the renderer's `window.api`.
    /// Operational errors remain errors, so adapters can render `{ok:0,error}`.
    pub fn call(&self, method: &str, args: Value) -> Result<Value, String> {
        let args = args.as_array().ok_or("Arguments must be an array")?;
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
            return result;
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
        Err(format!(
            "Unsupported operation in the initial Rust migration: {method}"
        ))
    }
}

pub(crate) fn string_arg(args: &[Value], index: usize) -> Result<&str, String> {
    args.get(index)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && !s.contains('\0'))
        .ok_or_else(|| format!("Argument {index} must be a non-empty string without NUL bytes"))
}

#[cfg(test)]
mod tests {
    use super::*;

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
            .contains("Unsupported"));
    }
}
