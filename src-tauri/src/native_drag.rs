//! GTK receives the physical pointer event; IPC only prepares the selected files.
//! Starting the drag inside that event also retains Wayland's input serial.
use gtk::{gdk, glib, prelude::*};
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    collections::HashMap,
    path::{Component, Path},
    rc::Rc,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tauri::{Emitter, Manager, State, WebviewWindow};

struct Prepared {
    uris: Vec<String>,
    immediate: bool,
    at: Instant,
}

struct PendingGesture {
    generation: u64,
    prepared: Option<Prepared>,
}

#[derive(Default)]
struct RegistryState {
    pending: Mutex<HashMap<String, PendingGesture>>,
    next_generation: AtomicU64,
}

#[derive(Clone, Default)]
pub struct Registry(Arc<RegistryState>);

impl Registry {
    fn next_generation(&self) -> u64 {
        self.0.next_generation.fetch_add(1, Ordering::Relaxed)
    }

    fn begin(&self, label: &str) {
        self.0.pending.lock().unwrap().insert(
            label.into(),
            PendingGesture {
                generation: self.next_generation(),
                prepared: None,
            },
        );
    }

    fn preparation_token(&self, label: &str) -> Option<u64> {
        let mut pending = self.0.pending.lock().unwrap();
        let gesture = pending.get_mut(label)?;
        // A second preparation in the same pointer gesture also supersedes any
        // earlier asynchronous filesystem work for that gesture.
        gesture.generation = self.next_generation();
        gesture.prepared = None;
        Some(gesture.generation)
    }

    fn is_current(&self, label: &str, generation: u64) -> bool {
        self.0
            .pending
            .lock()
            .unwrap()
            .get(label)
            .is_some_and(|gesture| gesture.generation == generation)
    }

    fn finish(&self, label: &str, generation: u64, prepared: Prepared) -> bool {
        let mut pending = self.0.pending.lock().unwrap();
        let Some(gesture) = pending.get_mut(label) else {
            return false;
        };
        if gesture.generation != generation {
            return false;
        }
        gesture.prepared = Some(prepared);
        true
    }

    /// Invalidate in-flight preparations as well as already prepared paths.
    /// The desktop shell also calls this when a window is destroyed.
    pub fn forget(&self, label: &str) {
        self.0.pending.lock().unwrap().remove(label);
    }
}

fn file_uris(paths: Vec<String>) -> Result<Vec<String>, String> {
    if paths.is_empty() || paths.len() > 1000 {
        return Err("Drag requires between 1 and 1000 files".into());
    }
    paths
        .into_iter()
        .map(|value| {
            let path = Path::new(&value);
            if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
                return Err("Drag requires absolute file paths without parent traversal".into());
            }
            std::fs::symlink_metadata(path)
                .map_err(|e| format!("Cannot drag {}: {e}", path.display()))?;
            // Preserve symlinks and escape line breaks, '#', '%' and Unicode as URI data.
            url::Url::from_file_path(path)
                .map(|url| url.to_string())
                .map_err(|_| "Invalid file path".into())
        })
        .collect()
}

#[tauri::command]
pub async fn prepare_drag(
    window: WebviewWindow,
    registry: State<'_, Registry>,
    paths: Vec<String>,
    immediate: bool,
) -> Result<Value, String> {
    let cancelled = || json!({"ok":0,"code":"cancelled","action":"copy"});
    let Some(generation) = registry.preparation_token(window.label()) else {
        return Ok(cancelled());
    };
    let prepared = tauri::async_runtime::spawn_blocking(move || file_uris(paths))
        .await
        .map_err(|e| e.to_string())?;
    // A release, new press, newer preparation or window destruction makes this
    // response obsolete. Never resurrect its paths after the await.
    if !registry.is_current(window.label(), generation) {
        return Ok(cancelled());
    }
    let published = registry.finish(
        window.label(),
        generation,
        Prepared {
            uris: prepared?,
            immediate,
            at: Instant::now(),
        },
    );
    Ok(if published {
        json!({"ok":1,"action":"copy"})
    } else {
        cancelled()
    })
}

#[tauri::command]
pub fn cancel_drag(window: WebviewWindow, registry: State<'_, Registry>) {
    registry.forget(window.label());
}

#[derive(Default)]
struct Gesture {
    start: Option<(f64, f64)>,
    uris: Vec<String>,
}

pub fn install(window: &WebviewWindow) -> tauri::Result<()> {
    let registry = window.state::<Registry>().inner().clone();
    let window = window.clone();
    let emitter = window.clone();
    let label = window.label().to_string();
    window.with_webview(move |platform| {
        let widget = platform.inner();
        widget.add_events(
            gdk::EventMask::POINTER_MOTION_MASK
                | gdk::EventMask::BUTTON_PRESS_MASK
                | gdk::EventMask::BUTTON_RELEASE_MASK,
        );
        let gesture = Rc::new(RefCell::new(Gesture::default()));
        let press = gesture.clone();
        let pending = registry.clone();
        let key = label.clone();
        widget.connect_button_press_event(move |_, event| {
            if event.button() == 1 {
                pending.begin(&key);
                press.borrow_mut().start = Some(event.position());
            }
            glib::Propagation::Proceed
        });
        let release = gesture.clone();
        let pending = registry.clone();
        let key = label.clone();
        widget.connect_button_release_event(move |_, event| {
            if event.button() == 1 {
                release.borrow_mut().start = None;
                pending.forget(&key);
            }
            glib::Propagation::Proceed
        });
        let motion = gesture.clone();
        let pending = registry.clone();
        let key = label.clone();
        let started = emitter.clone();
        widget.connect_motion_notify_event(move |widget, event| {
            if !event.state().contains(gdk::ModifierType::BUTTON1_MASK) {
                return glib::Propagation::Proceed;
            }
            let Some((sx, sy)) = motion.borrow().start else {
                return glib::Propagation::Proceed;
            };
            let (x, y) = event.position();
            if (x - sx).abs().max((y - sy).abs()) < 8.0 {
                return glib::Propagation::Proceed;
            }
            let mut requests = pending.0.pending.lock().unwrap();
            let Some(request) = requests
                .get(&key)
                .and_then(|gesture| gesture.prepared.as_ref())
            else {
                return glib::Propagation::Proceed;
            };
            if request.at.elapsed() > Duration::from_secs(10) {
                requests.remove(&key);
                return glib::Propagation::Proceed;
            }
            let edge = x < 32.0
                || y < 32.0
                || x > widget.allocated_width() as f64 - 32.0
                || y > widget.allocated_height() as f64 - 32.0;
            if !request.immediate && !edge {
                return glib::Propagation::Proceed;
            }
            let request = requests.remove(&key).unwrap().prepared.unwrap();
            drop(requests);
            {
                let mut state = motion.borrow_mut();
                state.start = None;
                state.uris = request.uris;
            }
            let targets = gtk::TargetList::new(&[
                gtk::TargetEntry::new("text/uri-list", gtk::TargetFlags::OTHER_APP, 0),
                gtk::TargetEntry::new("text/plain", gtk::TargetFlags::OTHER_APP, 1),
            ]);
            let _ = started.emit_to(
                started.label(),
                "native-drag",
                json!({"phase":"started","action":"copy"}),
            );
            // Offer COPY only. The receiver owns its copy and this app never deletes a source.
            if let Some(context) = widget.drag_begin_with_coordinates(
                &targets,
                gdk::DragAction::COPY,
                1,
                Some(event),
                -1,
                -1,
            ) {
                context.drag_set_icon_name("text-x-generic", 0, 0);
            } else {
                *motion.borrow_mut() = Gesture::default();
                let _ = started.emit_to(
                    started.label(),
                    "native-drag",
                    json!({"phase":"ended","action":"copy"}),
                );
            }
            glib::Propagation::Stop
        });
        let data = gesture.clone();
        widget.connect_drag_data_get(move |_, _, selection, info, _| {
            let state = data.borrow();
            if info == 0 {
                let uris: Vec<&str> = state.uris.iter().map(String::as_str).collect();
                selection.set_uris(&uris);
            } else {
                selection.set_text(&state.uris.join("\r\n"));
            }
        });
        let ended = gesture.clone();
        widget.connect_drag_end(move |_, _| {
            let ours = !ended.borrow().uris.is_empty();
            *ended.borrow_mut() = Gesture::default();
            if ours {
                let _ = emitter.emit_to(
                    emitter.label(),
                    "native-drag",
                    json!({"phase":"ended","action":"copy"}),
                );
            }
        });
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn prepared(uri: &str) -> Prepared {
        Prepared {
            uris: vec![uri.into()],
            immediate: true,
            at: Instant::now(),
        }
    }

    #[test]
    fn obsolete_preparations_cannot_replace_a_later_pointer_gesture() {
        let registry = Registry::default();
        registry.begin("photos-1");
        let late = registry.preparation_token("photos-1").unwrap();
        registry.forget("photos-1");
        registry.begin("photos-1");
        let current = registry.preparation_token("photos-1").unwrap();
        assert!(registry.finish("photos-1", current, prepared("file:///new")));
        assert!(!registry.finish("photos-1", late, prepared("file:///old")));
        let state = registry.0.pending.lock().unwrap();
        assert_eq!(
            state["photos-1"].prepared.as_ref().unwrap().uris,
            ["file:///new"]
        );
    }

    #[test]
    fn cancel_destroy_and_new_preparations_invalidate_pending_work() {
        let registry = Registry::default();
        assert!(registry.preparation_token("photos-1").is_none());
        registry.begin("photos-1");
        let earlier = registry.preparation_token("photos-1").unwrap();
        let newer = registry.preparation_token("photos-1").unwrap();
        assert!(!registry.finish("photos-1", earlier, prepared("file:///old")));
        assert!(registry.finish("photos-1", newer, prepared("file:///new")));
        registry.forget("photos-1");
        assert!(!registry.finish("photos-1", newer, prepared("file:///new")));
        assert!(registry.0.pending.lock().unwrap().is_empty());
        // Reusing a label after destruction cannot revive an old preparation.
        registry.begin("photos-1");
        assert!(!registry.finish("photos-1", newer, prepared("file:///new")));
    }

    #[test]
    fn outgoing_uris_preserve_file_identity_and_escape_markup() {
        let dir = std::env::temp_dir().join(format!("fluent-drag-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("quotes'\"#%\nñ.txt");
        std::fs::write(&file, "fixture").unwrap();
        let uris = file_uris(vec![file.to_string_lossy().into()]).unwrap();
        assert_eq!(
            url::Url::parse(&uris[0]).unwrap().to_file_path().unwrap(),
            file
        );
        assert!(!uris[0].contains('\n'));
        assert!(file_uris(vec!["relative.txt".into()]).is_err());
        assert!(file_uris(Vec::new()).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
