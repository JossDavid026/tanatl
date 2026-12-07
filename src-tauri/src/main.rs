#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod automation_watch;
mod desktop;
mod folder_watch;
mod native_drag;
mod tasks;
mod terminal;
mod video;
mod windows;
use desktop::take_file_requests;
use folder_watch::watch_folders;
use native_drag::{cancel_drag, prepare_drag};

use explorer_core::ExplorerCore;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};
use tauri::{Emitter, Manager, State, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

const NEW_WINDOW_ARG: &str = "--new-window";

struct Runtime {
    core: Arc<ExplorerCore>,
    videos: video::Videos,
    tasks: Arc<tasks::Tasks>,
    triggers: Arc<automation_watch::Registry>,
    photos: Mutex<HashMap<String, Value>>,
    next_photo: AtomicU64,
    next_window: AtomicU64,
    cache_gate: Arc<tauri::async_runtime::Mutex<()>>,
}

impl Runtime {
    fn open_window(&self, app: &tauri::AppHandle, folder: &str) -> Result<String, String> {
        windows::open_secondary(
            app,
            self.next_window.fetch_add(1, Ordering::Relaxed),
            folder,
        )
    }
}

/// Carpetas pedidas desde fuera (xdg-open, «Abrir carpeta», el lanzador) que la
/// ventana principal todavía no abre. Las toma `take_open_requests`.
#[derive(Default)]
struct OpenRequests(Mutex<Vec<String>>);

/// Convierte argumentos de línea de comandos (rutas o URI file://, relativas a `cwd`)
/// en carpetas existentes. Un archivo abre su carpeta; lo que no es local se ignora.
fn folders_from_args<I: IntoIterator<Item = String>>(args: I, cwd: &Path) -> Vec<String> {
    args.into_iter()
        .filter(|arg| !arg.is_empty() && !arg.starts_with('-'))
        .filter_map(|arg| {
            let path = if arg.contains("://") {
                url::Url::parse(&arg).ok()?.to_file_path().ok()?
            } else {
                PathBuf::from(&arg)
            };
            let path = std::fs::canonicalize(cwd.join(path)).ok()?;
            let folder = if path.is_dir() {
                path
            } else {
                path.parent()?.to_path_buf()
            };
            folder.to_str().map(str::to_owned)
        })
        .collect()
}

/// Separa las direcciones de teléfonos y cámaras (`mtp:udi=…` del notificador de
/// dispositivos de Plasma, `mtp://`, `gphoto2://`, `afc://`) de las carpetas locales.
fn split_args<I: IntoIterator<Item = String>>(args: I, cwd: &Path) -> (Vec<String>, Vec<String>) {
    let (devices, paths): (Vec<_>, Vec<_>) = args
        .into_iter()
        .partition(|arg| explorer_core::portable::is_device_uri(arg));
    (folders_from_args(paths, cwd), devices)
}

/// Monta cada dispositivo en segundo plano (puede esperar a que el teléfono se
/// desbloquee) y abre su carpeta en una pestaña; si falla, la ventana muestra el motivo.
fn open_devices(app: &tauri::AppHandle, uris: Vec<String>) {
    for uri in uris.into_iter().take(4) {
        let app = app.clone();
        std::thread::spawn(move || {
            let result = explorer_core::portable::open(&uri);
            let handle = app.clone();
            let _ = app.run_on_main_thread(move || {
                let payload = match result.map(|path| path.to_str().map(str::to_owned)) {
                    Ok(Some(folder)) => {
                        handle
                            .state::<OpenRequests>()
                            .0
                            .lock()
                            .unwrap()
                            .push(folder);
                        Value::Null
                    }
                    Ok(None) => json!({"error":"La carpeta del dispositivo no es representable"}),
                    Err(error) => json!({ "error": error }),
                };
                if let Some(window) = windows::ensure_request_target(&handle) {
                    windows::focus(&window);
                    let _ = window.emit_to(window.label(), "fx:open-paths", payload);
                }
            });
        });
    }
}

#[tauri::command]
fn take_open_requests(requests: State<'_, OpenRequests>) -> Vec<String> {
    std::mem::take(&mut *requests.0.lock().unwrap())
}

#[tauri::command]
async fn backend_call(
    window: WebviewWindow,
    runtime: State<'_, Arc<Runtime>>,
    method: String,
    args: Value,
) -> Result<Value, String> {
    if method == "resourcePolicy" {
        let core = runtime.core.clone();
        let windows = window
            .app_handle()
            .webview_windows()
            .keys()
            .filter(|l| windows::is_explorer(l))
            .count()
            .max(1);
        return tauri::async_runtime::spawn_blocking(move || {
            let mut data = core.call("resourcePolicy", args)?;
            data["windows"] = json!(windows);
            Ok(data)
        })
        .await
        .map_err(|e| e.to_string())?;
    }
    if method == "taskList" {
        let runtime = runtime.inner().clone();
        return tauri::async_runtime::spawn_blocking(move || {
            let mut result = runtime.core.call("transferList", json!([]))?;
            result["tasks"] = json!(runtime.tasks.list());
            Ok(result)
        })
        .await
        .map_err(|e| e.to_string())?;
    }
    if method == "taskDetach" {
        runtime.tasks.detach(
            window.label(),
            args[0].as_u64().ok_or("Falta el identificador")?,
        )?;
        let _ = window.app_handle().emit("fx:tasks-changed", ());
        return Ok(json!({"ok":1}));
    }
    if method == "taskCancel" {
        let id = args[0].as_u64().ok_or("Identificador de tarea inválido")?;
        runtime.tasks.cancel(id);
        return Ok(json!({"ok":1}));
    }
    if method == "conversionCapabilities" {
        let core = runtime.core.clone();
        let video = args[0].as_str() == Some("video");
        return tauri::async_runtime::spawn_blocking(move || {
            if video {
                explorer_core::conversion::video_engines(&core.resources)
            } else {
                explorer_core::conversion::capabilities()
            }
        })
        .await
        .map_err(|e| e.to_string());
    }
    if matches!(method.as_str(), "convertFiles" | "checkConversion") {
        let check = method == "checkConversion";
        let id = args[0].as_u64().ok_or("Falta el identificador")?;
        let request: explorer_core::conversion::Request =
            serde_json::from_value(args[1].clone())
                .map_err(|e| format!("Conversión inválida: {e}"))?;
        request.validate()?;
        let core = runtime.core.clone();
        let run = runtime.tasks.start(
            window.label(),
            id,
            if check { "conversionCheck" } else { "convert" },
            request.destination(),
        )?;
        let _ = window.app_handle().emit("fx:tasks-changed", ());
        let result = tauri::async_runtime::spawn_blocking(move || {
            if check {
                let result = explorer_core::conversion::check_selection(
                    &request,
                    &core.resources,
                    &run.cancel,
                    |done, total| {
                        run.running();
                        run.conversion_progress(done, total, None);
                    },
                );
                run.finish(
                    result.as_ref().map(|_| ()).map_err(String::as_str),
                    run.cancel.load(Ordering::Relaxed),
                    None,
                    true,
                );
                return result;
            }
            let result = explorer_core::conversion::run_managed(
                &request,
                &core.resources,
                &run.cancel,
                |done, total, percent| {
                    run.running();
                    run.conversion_progress(done, total, percent);
                },
            );
            let cancelled = result.as_ref().map_or_else(
                |_| run.cancel.load(Ordering::Relaxed),
                |report| report.cancelled,
            );
            let detail = result.as_ref().ok().map(|report| {
                format!(
                    "Archivos guardados: {} · Omitidos: {} · Errores: {}",
                    report.outputs.len(),
                    report.skipped.len(),
                    report.errors.len(),
                )
            });
            let status = result.as_ref().map_err(String::as_str).and_then(|report| {
                report
                    .errors
                    .first()
                    .map_or(Ok(()), |error| Err(error.message.as_str()))
            });
            run.finish(status, cancelled, detail, false);
            result.map(|report| json!({"ok":1,"report":report}))
        })
        .await;
        let _ = window.app_handle().emit("fx:tasks-changed", ());
        return result.map_err(|e| e.to_string())?;
    }
    if method == "analyzeFiles" {
        let id = args[0].as_u64().ok_or("Falta el identificador")?;
        let mode = args[1].as_str().unwrap_or_default().to_owned();
        if !matches!(
            mode.as_str(),
            "hash"
                | "storage"
                | "compare"
                | "duplicates"
                | "indexSearch"
                | "indexBuild"
                | "indexRemove"
                | "indexRefresh"
                | "visualCompare"
                | "automationPreview"
                | "imageSimilarity"
                | "contentIndex"
                | "semanticIndex"
                | "gitOperation"
                | "tailnet"
                | "connectionMount"
        ) {
            return Err("Análisis desconocido".into());
        }
        let root = PathBuf::from(args[2].as_str().ok_or("Falta la ruta")?);
        let git_options = args[3].clone();
        let rule = if mode == "automationPreview" {
            Some(
                serde_json::from_value::<explorer_core::automation::Rule>(args[3].clone())
                    .map_err(|e| format!("Regla inválida · {e}"))?,
            )
        } else {
            None
        };
        let other = args[3].as_str().map(str::to_owned);
        let page = args[4].as_u64().unwrap_or(1).clamp(1, u32::MAX as u64) as u32;
        let core = runtime.core.clone();
        let run = runtime.tasks.start(window.label(), id, &mode, &root)?;
        let notify = mode != "indexSearch";
        if notify {
            let _ = window.app_handle().emit("fx:tasks-changed", ());
        }
        let result = tauri::async_runtime::spawn_blocking(move || {
            use explorer_core::performance::Priority;
            let mut paths = vec![root.as_path()];
            if matches!(mode.as_str(), "compare" | "visualCompare") {
                if let Some(p) = other.as_deref() {
                    paths.push(Path::new(p));
                }
            }
            if let Some(spec) = &rule {
                paths.extend(spec.sources.iter().map(|p| p.as_path()));
            }
            let index_tool = matches!(
                mode.as_str(),
                "imageSimilarity" | "contentIndex" | "semanticIndex"
            );
            let priority =
                if mode == "indexRefresh" || (index_tool && git_options["operation"] == "build") {
                    Priority::Background
                } else {
                    Priority::Active
                };
            let result = core
                .resources
                .acquire(priority, &paths, Some(&run.cancel))
                .and_then(|_permit| {
                    run.running();
                    if mode == "connectionMount" {
                        explorer_core::connections::profile_task(
                            &core,
                            "connectionMount",
                            &git_options,
                            Some(run.cancel.clone()),
                        )
                    } else if mode == "tailnet" {
                        explorer_core::connections::task(&core, &git_options, &run.cancel)
                    } else if mode == "gitOperation" {
                        explorer_core::git::operate(&core, &root, &git_options, &run.cancel)
                    } else if let Some(spec) = rule.as_ref() {
                        explorer_core::automation::simulate(
                            &core,
                            spec,
                            &run.cancel,
                            |scanned, matched| run.count_progress(scanned as u64, matched as u64),
                        )
                    } else if index_tool {
                        explorer_core::intelligence::run(
                            &core,
                            &mode,
                            &root,
                            &git_options,
                            &run.cancel,
                            |scanned, indexed| run.count_progress(scanned as u64, indexed as u64),
                        )
                    } else if mode.starts_with("index") {
                        explorer_core::folder_index::run_with_progress(
                            &core,
                            &mode,
                            &root,
                            other.as_deref().unwrap_or_default(),
                            &run.cancel,
                            |directories, changes| {
                                run.count_progress(directories as u64, changes as u64)
                            },
                        )
                    } else if mode == "visualCompare" {
                        let right = other.as_deref().ok_or("Selecciona dos archivos")?;
                        explorer_core::visual_compare::run(
                            &root,
                            Path::new(right),
                            core.resources.budget().preview_side,
                            page,
                            &run.cancel,
                        )
                    } else {
                        explorer_core::analysis::run_with_progress(
                            &mode,
                            &root,
                            other.as_deref().map(Path::new),
                            &run.cancel,
                            |done, total| run.hash_progress(done, total),
                        )
                    }
                });
            let cancelled = result.is_err() && run.cancel.load(Ordering::Relaxed);
            let detail = result
                .as_ref()
                .ok()
                .and_then(|v| v["hash"].as_str().map(String::from));
            let skip = mode == "indexSearch"
                || result
                    .as_ref()
                    .is_ok_and(|v| v["skipped"] == true && mode == "indexRefresh");
            run.finish(
                result.as_ref().map(|_| ()).map_err(String::as_str),
                cancelled,
                detail,
                skip,
            );
            result
        })
        .await;
        if notify {
            let _ = window.app_handle().emit("fx:tasks-changed", ());
        }
        return result.map_err(|e| e.to_string())?;
    }
    if method == "getSortedList" {
        return Ok(runtime
            .photos
            .lock()
            .unwrap()
            .remove(window.label())
            .unwrap_or(Value::Null));
    }
    if method == "openTerminal" {
        let path = args[0].as_str().unwrap_or_default().to_owned();
        let toggle = args[1].as_bool().unwrap_or(false);
        return Ok(terminal::open(&window, path, toggle)
            .await
            .unwrap_or_else(|error| json!({"ok":0,"error":error})));
    }
    if method == "videoPrepare" {
        let path = args[0].as_str().unwrap_or_default().to_owned();
        let label = window.label().to_owned();
        let runtime = runtime.inner().clone();
        let result =
            tauri::async_runtime::spawn_blocking(move || runtime.videos.prepare(label, &path))
                .await
                .map_err(|e| e.to_string())?;
        return Ok(result.unwrap_or_else(|error| json!({"ok":0,"error":error})));
    }
    if method == "videoRelease" {
        if let Some(id) = args[0].as_str() {
            runtime.videos.release(window.label(), Some(id));
        }
        return Ok(json!({"ok":1}));
    }
    let core = runtime.core.clone();
    let triggers = runtime.triggers.clone();
    let refresh_rules = matches!(
        method.as_str(),
        "automationMode" | "automationSave" | "automationRemove"
    );
    let precache = matches!(method.as_str(), "memoryCacheFolder" | "memorySyncFolder");
    let guard = if precache {
        // Background pre-caching releases the core decoder between images.
        // A separate queue lets Photos render without waiting for the whole folder.
        Some(runtime.cache_gate.clone().lock_owned().await)
    } else {
        None
    };
    Ok(
        match tauri::async_runtime::spawn_blocking(move || {
            let _guard = guard;
            let result = core.call(&method, args)?;
            if refresh_rules {
                triggers.reload(core)?;
            }
            Ok::<_, String>(result)
        })
        .await
        {
            Ok(Ok(value)) => value,
            Ok(Err(error)) => json!({"ok":0,"error":error}),
            Err(error) => json!({"ok":0,"error":format!("La operación falló: {error}")}),
        },
    )
}

#[tauri::command]
fn search_cancel(window: WebviewWindow, runtime: State<'_, Arc<Runtime>>, id: u64) {
    runtime.tasks.cancel_owner(window.label(), Some(id));
}

#[tauri::command]
fn search_start(
    window: WebviewWindow,
    runtime: State<'_, Arc<Runtime>>,
    id: u64,
    root: String,
    query: String,
    opts: Option<Value>,
) -> Result<(), String> {
    if !PathBuf::from(&root).is_absolute() {
        return Err("La búsqueda necesita una ruta de carpeta absoluta".into());
    }
    let runtime = runtime.inner().clone();
    let opts = opts.unwrap_or(Value::Null);
    let filters: explorer_core::search::Filters =
        serde_json::from_value(opts.get("filters").cloned().unwrap_or_else(|| json!({})))
            .map_err(|e| e.to_string())?;
    let roots = filters.roots(Path::new(&root))?;
    let run = runtime
        .tasks
        .start(window.label(), id, "search", Path::new(&root))?;
    let cancel = run.cancel.clone();
    let _ = window.app_handle().emit("fx:tasks-changed", ());
    let max_results = opts["maxResults"].as_u64().unwrap_or(5000).clamp(1, 5000) as usize;
    let max_depth = opts["maxDepth"].as_u64().unwrap_or(16).min(32) as usize;
    tauri::async_runtime::spawn_blocking(move || {
        let paths: Vec<&Path> = roots.iter().map(PathBuf::as_path).collect();
        let permit = runtime.core.resources.acquire(
            explorer_core::performance::Priority::Active,
            &paths,
            Some(&cancel),
        );
        let mut cancelled = false;
        let result = permit.and_then(|_permit| {
            run.running();
            explorer_core::search::search_directories(
                &roots,
                &query,
                max_results,
                max_depth,
                &filters,
                &cancel,
                |event, mut payload| {
                    if event == "progress" || event == "done" {
                        run.progress(&payload);
                    }
                    if event == "done" {
                        cancelled = payload["cancelled"].as_bool().unwrap_or(false);
                    }
                    payload["id"] = json!(id);
                    // Sólo a la ventana que buscó: cada ventana numera sus búsquedas desde cero.
                    let _ = window.emit_to(window.label(), &format!("search:{event}"), payload);
                },
            )
        });
        cancelled |= result.is_err() && cancel.load(Ordering::Relaxed);
        run.finish(
            result.as_ref().map(|_| ()).map_err(String::as_str),
            cancelled,
            None,
            false,
        );
        let _ = window.app_handle().emit("fx:tasks-changed", ());
        if let Err(error) = result {
            let _ = window.emit_to(
                window.label(),
                "search:done",
                if cancelled {
                    json!({"id":id,"count":0,"scanned":0,"capped":false,"cancelled":true})
                } else {
                    json!({"id":id,"count":0,"scanned":0,"capped":false,"error":error})
                },
            );
        }
    });
    Ok(())
}

#[tauri::command]
async fn open_photos(
    app: tauri::AppHandle,
    runtime: State<'_, Arc<Runtime>>,
    folder: String,
    image: String,
    sorted: Vec<String>,
) -> Result<Value, String> {
    let label = format!(
        "photos-{}",
        runtime.next_photo.fetch_add(1, Ordering::Relaxed)
    );
    if !sorted.is_empty() {
        runtime.photos.lock().unwrap().insert(
            label.clone(),
            json!({"sortedPaths":sorted,"startImage":image}),
        );
    }
    let query: String = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("folder", &folder)
        .append_pair("image", &image)
        .finish();
    let window = WebviewWindowBuilder::new(
        &app,
        &label,
        WebviewUrl::App(format!("photos.html?{query}").into()),
    )
    .title("Fluent Fotos")
    .inner_size(1040.0, 660.0)
    .min_inner_size(700.0, 500.0)
    .decorations(false)
    .build();
    match window {
        Ok(window) => {
            native_drag::install(&window).map_err(|e| e.to_string())?;
            let _ = window.set_focus();
            Ok(json!({"ok":1,"label":label}))
        }
        Err(error) => {
            runtime.photos.lock().unwrap().remove(&label);
            Err(error.to_string())
        }
    }
}

#[tauri::command]
fn open_window(
    app: tauri::AppHandle,
    runtime: State<'_, Arc<Runtime>>,
    folder: String,
) -> Result<String, String> {
    runtime.open_window(&app, &folder)
}

// Integration harness exists only in debug or explicitly opted-in qa builds, with files isolated by scripts/smoke.py.
#[cfg(any(debug_assertions, feature = "qa"))]
#[tauri::command]
fn smoke_report(app: tauri::AppHandle, report: Value) -> Result<(), String> {
    let path = std::env::var("FLUENT_SMOKE_REPORT").map_err(|_| "Smoke harness is not active")?;
    std::fs::write(path, serde_json::to_vec_pretty(&report).unwrap()).map_err(|e| e.to_string())?;
    // The close regression must exit through the shipped titlebar/ACL path.
    if std::env::var_os("FLUENT_PREVIEW").is_none() && report["expectClose"] != true {
        app.exit(if report["ok"].as_bool() == Some(true) {
            0
        } else {
            1
        });
    }
    Ok(())
}

fn main() {
    // Mismo nombre que el .desktop: así Wayland (app_id) y X11 (WM_CLASS) agrupan la
    // ventana con su lanzador sin importar cómo se haya llamado el binario.
    gtk::glib::set_prgname(Some("com.dvguzman.tanatl"));
    let core = {
        #[cfg(any(debug_assertions, feature = "qa"))]
        if let Ok(root) = std::env::var("FLUENT_SMOKE_ROOT") {
            let root = PathBuf::from(root);
            ExplorerCore::with_dirs(root.join("files"), root.join("config"), root.join("cache"))
        } else {
            ExplorerCore::new()
        }
        #[cfg(not(any(debug_assertions, feature = "qa")))]
        ExplorerCore::new()
    }
    .expect("No se pudieron preparar las carpetas de Tanatl");
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("--mount-network-at-login"))
    {
        if let Err(e) = core.mount_network_at_login() {
            eprintln!("Tanatl: {e}");
        }
        return;
    }
    let runtime = Arc::new(Runtime {
        core: Arc::new(core),
        videos: video::Videos::default(),
        tasks: Default::default(),
        triggers: Default::default(),
        photos: Mutex::new(HashMap::new()),
        next_photo: AtomicU64::new(1),
        next_window: AtomicU64::new(1),
        cache_gate: Arc::new(tauri::async_runtime::Mutex::new(())),
    });
    let cwd = std::env::current_dir().unwrap_or_default();
    let (requested, devices) = split_args(std::env::args().skip(1), &cwd);
    // Las pruebas aisladas abren su propia instancia aunque haya otra abierta.
    #[cfg(any(debug_assertions, feature = "qa"))]
    let isolated = std::env::var_os("FLUENT_SMOKE_REPORT").is_some();
    #[cfg(not(any(debug_assertions, feature = "qa")))]
    let isolated = false;
    let builder = tauri::Builder::default();
    // El lanzador (sin argumentos) y --new-window abren otra ventana. Las
    // peticiones de carpetas de otras aplicaciones conservan su apertura en pestañas.
    let builder = if isolated {
        builder
    } else {
        builder.plugin(tauri_plugin_single_instance::init(|app, argv, cwd| {
            let mut args = argv.into_iter().skip(1).peekable();
            let new_window = args.peek().is_none_or(|arg| arg == NEW_WINDOW_ARG);
            let (mut folders, devices) = split_args(args, Path::new(&cwd));
            if folders.is_empty() && devices.is_empty() {
                folders.extend(std::env::var("HOME").ok());
            }
            if new_window {
                let handle = app.clone();
                let _ = app.run_on_main_thread(move || {
                    let runtime = handle.state::<Arc<Runtime>>();
                    for folder in folders {
                        if let Err(error) = runtime.open_window(&handle, &folder) {
                            eprintln!("No se pudo abrir una ventana de Tanatl: {error}");
                        }
                    }
                });
            } else if !folders.is_empty() {
                app.state::<OpenRequests>()
                    .0
                    .lock()
                    .unwrap()
                    .extend(folders);
                // Si la principal ya se cerró, las atiende otra ventana del explorador o una principal nueva.
                if let Some(window) = windows::ensure_request_target(app) {
                    windows::focus(&window);
                    let _ = window.emit_to(window.label(), "fx:open-paths", ());
                }
            }
            open_devices(app, devices);
        }))
    };
    let builder = builder
        .manage(folder_watch::Registry::default())
        .manage(runtime)
        .manage(OpenRequests(Mutex::new(requested)))
        .manage(desktop::Requests::default())
        .manage(native_drag::Registry::default())
        .setup(move |app| {
            if let Err(error) = desktop::install(app.handle(), isolated) {
                eprintln!("Integración de escritorio: {error}");
            }
            let runtime = app.state::<Arc<Runtime>>();
            if let Err(e) = runtime.triggers.reload(runtime.core.clone()) {
                eprintln!("Disparadores de automatización: {e}");
            }
            // Después de install: el monitor de volúmenes de GIO nace en el hilo principal.
            open_devices(app.handle(), devices);
            if let Some(window) = app.get_webview_window("main") {
                native_drag::install(&window)?;
            }
            Ok(())
        })
        .plugin(tauri_plugin_dialog::init())
        .plugin(
            tauri::plugin::Builder::<tauri::Wry>::new("local-navigation")
                .on_navigation(|_, url| {
                    url.scheme() == "tauri"
                        || matches!(url.host_str(), Some("tauri.localhost" | "localhost"))
                })
                .build(),
        )
        .on_window_event(|window, event| {
            if matches!(event, tauri::WindowEvent::Destroyed) {
                if windows::is_explorer(window.label()) {
                    windows::notify_budget_change(window.app_handle(), Some(window.label()));
                }
                window
                    .state::<native_drag::Registry>()
                    .forget(window.label());
                window
                    .state::<folder_watch::Registry>()
                    .forget(window.label());
                let runtime = window.state::<Arc<Runtime>>();
                runtime.photos.lock().unwrap().remove(window.label());
                runtime.videos.release(window.label(), None);
                runtime.tasks.cancel_owner(window.label(), None);
            }
        });
    #[cfg(any(debug_assertions, feature = "qa"))]
    let builder = builder
        .invoke_handler(tauri::generate_handler![
            take_file_requests,
            backend_call,
            search_start,
            search_cancel,
            open_photos,
            open_window,
            watch_folders,
            prepare_drag,
            cancel_drag,
            take_open_requests,
            smoke_report
        ])
        .on_page_load(|window, payload| {
            if payload.event() == tauri::webview::PageLoadEvent::Finished
                && std::env::var_os("FLUENT_SMOKE_REPORT").is_some()
            {
                let script = if std::env::var_os("FLUENT_DRAG_QA").is_some() {
                    include_str!("../../tests/drag.js")
                } else if std::env::var_os("FLUENT_PREVIEW").is_some() {
                    include_str!("../../tests/preview.js")
                } else {
                    include_str!("../../tests/smoke.js")
                };
                let _ = window.eval(script);
            }
        });
    #[cfg(not(any(debug_assertions, feature = "qa")))]
    let builder = builder.invoke_handler(tauri::generate_handler![
        take_file_requests,
        backend_call,
        search_start,
        search_cancel,
        open_photos,
        open_window,
        watch_folders,
        prepare_drag,
        cancel_drag,
        take_open_requests
    ]);
    builder
        .run(tauri::generate_context!())
        .expect("No se pudo iniciar Tanatl");
}
