//! Non-recursive watches for the visible Explorer panes. Coalesce bursts before IPC.
use notify::{
    event::{AccessKind, AccessMode, ModifyKind},
    EventKind, RecommendedWatcher, RecursiveMode, Watcher,
};
use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tauri::{Emitter, State, WebviewWindow};

struct FolderWatch {
    _watcher: RecommendedWatcher,
    valid: Arc<AtomicBool>,
}
type Watches = Arc<Mutex<HashMap<PathBuf, FolderWatch>>>;
#[derive(Default)]
pub(crate) struct Registry(Mutex<HashMap<String, Watches>>);

impl Registry {
    pub(crate) fn forget(&self, label: &str) {
        self.0.lock().unwrap().remove(label);
    }
}

// None in the IPC payload asks for a full listing after an overflow or a change
// to the watched directory itself. Ordinary notifications carry only leaf names.
#[derive(Default)]
struct Batch {
    names: BTreeSet<String>,
    rescan: bool,
}

impl Batch {
    fn include(&mut self, folder: &Path, event: notify::Result<notify::Event>) {
        let Ok(event) = event else {
            self.rescan = true;
            return;
        };
        if event.need_rescan() || event.paths.is_empty() {
            self.rescan = true;
            return;
        }
        if self.rescan {
            return;
        }
        for item in event.paths {
            let Some(name) = item.file_name().and_then(|name| name.to_str()) else {
                self.rescan = true;
                break;
            };
            if item.parent() != Some(folder) {
                self.rescan = true;
                break;
            }
            // Hidden names are sent too; the window drops them while hidden files are off.
            self.names.insert(name.to_owned());
            if self.names.len() > 256 {
                self.rescan = true;
                break;
            }
        }
    }
}
fn monitor(window: WebviewWindow, folder: &Path) -> notify::Result<FolderWatch> {
    let pending: Arc<Mutex<Option<Batch>>> = Arc::default();
    let path = folder.to_owned();
    let valid = Arc::new(AtomicBool::new(true));
    let live = valid.clone();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        if let Ok(event) = &event {
            if !event.need_rescan()
                && !matches!(
                    event.kind,
                    EventKind::Create(_)
                        | EventKind::Modify(_)
                        | EventKind::Remove(_)
                        | EventKind::Access(AccessKind::Close(AccessMode::Write))
                )
            {
                return;
            }
            // A Linux watch follows the inode, even when another directory takes its name.
            if matches!(
                event.kind,
                EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
            ) && event.paths.contains(&path)
            {
                live.store(false, Ordering::Relaxed);
            }
        } else {
            live.store(false, Ordering::Relaxed);
        }
        let mut slot = pending.lock().unwrap();
        if let Some(batch) = slot.as_mut() {
            batch.include(&path, event);
            return;
        }
        let mut batch = Batch::default();
        batch.include(&path, event);
        if !batch.rescan && batch.names.is_empty() {
            return;
        }
        *slot = Some(batch);
        drop(slot);
        let (pending, window, path) = (pending.clone(), window.clone(), path.clone());
        gtk::glib::timeout_add_once(Duration::from_millis(180), move || {
            if let Some(batch) = pending.lock().unwrap().take() {
                let names = (!batch.rescan).then_some(batch.names);
                use tauri::Manager;
                explorer_core::git::invalidate(&window.state::<Arc<crate::Runtime>>().core, &path);
                let _ = window.emit_to(
                    window.label(),
                    "fx:folder-changed",
                    serde_json::json!({"folder":path,"names":names}),
                );
            }
        });
    })?;
    watcher.watch(folder, RecursiveMode::NonRecursive)?;
    Ok(FolderWatch {
        _watcher: watcher,
        valid,
    })
}

#[tauri::command]
pub(crate) async fn watch_folders(
    window: WebviewWindow,
    registry: State<'_, Registry>,
    runtime: State<'_, Arc<crate::Runtime>>,
    folders: Vec<PathBuf>,
) -> Result<Vec<PathBuf>, String> {
    if !(window.label() == "main" || window.label().starts_with(crate::windows::SECONDARY_PREFIX))
        || folders.len() > 2
        || folders.iter().any(|p| !p.is_absolute())
    {
        return Err("Solo se pueden vigilar las carpetas de los paneles visibles.".into());
    }
    let triggers = runtime.triggers.clone();
    let state = registry
        .0
        .lock()
        .unwrap()
        .entry(window.label().into())
        .or_default()
        .clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut watches = state.lock().unwrap();
        watches.retain(|path, watch| folders.contains(path) && watch.valid.load(Ordering::Relaxed));
        let mut unavailable = Vec::new();
        for folder in folders {
            if watches.contains_key(&folder) {
                continue;
            }
            triggers.opened(&folder);
            match monitor(window.clone(), &folder) {
                Ok(watcher) => {
                    watches.insert(folder, watcher);
                }
                Err(_) => unavailable.push(folder),
            }
        }
        unavailable
    })
    .await
    .map_err(|e| e.to_string())
}
